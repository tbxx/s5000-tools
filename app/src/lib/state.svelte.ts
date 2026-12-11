// App-wide state: the connected samplers and their memory, settings and the
// status line. Several samplers can be connected; the "active" one is what
// the front panel, meters and program editor use, and what `info`,
// `memory` and `connected` describe.
import { emit, listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { SvelteMap } from "svelte/reactivity";
import { api, message, type Activity, type Info, type Memory, type Origin, type SamplerMeta, type Settings } from "./api";

export interface SamplerView extends SamplerMeta {
  memory: Memory;
  /** Reading the memory list. */
  loading: boolean;
}

const empty = (): Memory => ({ samples: [], programs: [], multis: [] });

/** This window, so it can ignore its own broadcasts. */
const self = getCurrentWebviewWindow().label;

class AppState {
  samplers = $state<SamplerView[]>([]);
  connecting = $state(false);
  settings = $state<Settings>({ deps: true, replace: false, mode: "simulator" });
  status = $state("Not connected");
  error = $state<string | null>(null);
  /** Bumped when a sampler's memory changes (after a transfer, delete, …). */
  changed = $state(0);
  /** The settings file has been read. */
  loaded = $state(false);
  /** Each sampler's playing multi and its parts' voice counts. */
  activity = new SvelteMap<number, Activity>();

  get active(): SamplerView | undefined {
    return this.samplers.find((s) => s.active);
  }

  /** The active sampler, if connected. */
  get info(): Info | null {
    const a = this.active;
    if (!a || a.status !== "connected") return null;
    return { name: a.name, os_version: a.os_version, wave_free: a.wave_free, cpu_free: a.cpu_free, simulated: a.simulated };
  }

  get memory(): Memory {
    return this.active?.memory ?? empty();
  }

  get connected() {
    return this.info !== null;
  }

  sampler(id: number): SamplerView | undefined {
    return this.samplers.find((s) => s.id === id);
  }

  /** "S5000", or "S5000 · SIM 2" when several are connected. */
  label(id: number): string {
    const s = this.sampler(id);
    if (!s) return "sampler";
    return this.samplers.length > 1 ? `${s.product} · ${s.short_id}` : s.product;
  }

  async init() {
    try {
      const saved = await api.loadSettings();
      if (saved) Object.assign(this.settings, saved);
    } catch (e) {
      this.fail(e);
    }
    this.loaded = true;
    await listen<{ id: number; message: string }>("sampler-lost", ({ payload }) => {
      const s = this.sampler(payload.id);
      if (s) {
        s.status = "lost";
        s.memory = empty();
      }
      this.activity.delete(payload.id);
      this.fail(`${this.label(payload.id)}: ${payload.message}`);
    });
    // The sampler flags memory changes in its keep-alives, including those
    // made on its front panel. Several arrive together (one per item a
    // transfer adds), so the list is read once they settle.
    const timers = new Map<number, ReturnType<typeof setTimeout>>();
    await listen<number>("memory-changed", ({ payload: id }) => {
      clearTimeout(timers.get(id));
      timers.set(
        id,
        setTimeout(() => {
          timers.delete(id);
          void this.refresh(id);
        }, 400),
      );
    });
    // Which multi each sampler plays, and its parts' voices, as they change.
    await listen<Activity & { id: number }>("multi-activity", ({ payload: { id, ...a } }) => {
      if (this.sampler(id)?.status === "connected") this.activity.set(id, a);
    });
    // Other windows changed the settings, or connected, disconnected or
    // switched samplers.
    await listen<{ from: string; settings: Settings }>("settings-changed", ({ payload }) => {
      if (payload.from !== self) Object.assign(this.settings, payload.settings);
    });
    await listen<string>("samplers-changed", ({ payload: from }) => {
      if (from !== self) void this.resync();
    });
    // Samplers still connected from before a reload of the page.
    try {
      for (const m of await api.samplers()) this.track(m);
      for (const s of this.samplers) void this.refresh(s.id);
    } catch {
      // Not running in the app.
    }
  }

  save(patch: Partial<Settings>) {
    Object.assign(this.settings, patch);
    const settings = $state.snapshot(this.settings);
    api.saveSettings(settings).catch((e) => this.fail(e));
    void emit("settings-changed", { from: self, settings }).catch(() => {});
  }

  /** Tells the other windows the samplers changed. */
  private announce() {
    void emit("samplers-changed", self).catch(() => {});
  }

  /** Catches up with samplers another window connected, removed or made active. */
  private async resync() {
    try {
      const list = await api.samplers();
      this.samplers = this.samplers.filter((s) => list.some((m) => m.id === s.id));
      for (const id of [...this.activity.keys()]) if (!list.some((m) => m.id === id)) this.activity.delete(id);
      for (const m of list) {
        const was = this.sampler(m.id)?.status;
        const s = this.track(m);
        // New, or reconnected: read its memory.
        if (s.status === "connected" && was !== "connected") void this.refresh(s.id);
      }
    } catch (e) {
      this.fail(e);
    }
  }

  fail(e: unknown) {
    this.error = message(e);
  }

  say(text: string) {
    this.status = text;
    this.error = null;
  }

  private track(meta: SamplerMeta): SamplerView {
    const old = this.sampler(meta.id);
    if (old) {
      Object.assign(old, meta);
      return old;
    }
    this.samplers.push({ ...meta, memory: empty(), loading: false });
    return this.samplers[this.samplers.length - 1];
  }

  /** Mirrors which sampler the backend treats as active. */
  private async sync() {
    const list = await api.samplers();
    for (const s of this.samplers) s.active = list.find((m) => m.id === s.id)?.active ?? false;
  }

  /** Connects another sampler. */
  async add(origin: Origin): Promise<SamplerView | null> {
    this.connecting = true;
    this.error = null;
    try {
      const s = this.track(await api.addSampler(origin));
      this.say(`Connected to ${s.name}`);
      this.announce();
      await this.refresh(s.id);
      return s;
    } catch (e) {
      this.fail(e);
      return null;
    } finally {
      this.connecting = false;
    }
  }

  /** Connects a sampler (or a simulator) and makes it active. */
  async connect(origin: Origin) {
    const s = await this.add(origin);
    if (s) await this.setActive(s.id);
  }

  /** USB samplers the user disconnected: not reconnected automatically until
   *  they are unplugged or switched off. */
  dismissedUsb = new Set<string>();

  async remove(id: number) {
    const name = this.label(id);
    const s = this.sampler(id);
    if (s && !s.simulated && s.short_id.startsWith("USB ")) this.dismissedUsb.add(s.short_id.slice(4));
    await api.removeSampler(id).catch((e) => this.fail(e));
    this.samplers = this.samplers.filter((s) => s.id !== id);
    this.activity.delete(id);
    await this.sync().catch(() => {});
    this.announce();
    this.say(`Disconnected ${name}`);
  }

  /** Disconnects the active sampler. */
  async disconnect() {
    const a = this.active;
    if (a) await this.remove(a.id);
  }

  async setActive(id: number) {
    try {
      await api.setActive(id);
      for (const s of this.samplers) s.active = s.id === id;
      this.announce();
    } catch (e) {
      this.fail(e);
    }
  }

  async reconnect(id: number) {
    try {
      this.track(await api.reconnectSampler(id));
      this.say(`Reconnected ${this.label(id)}`);
      this.announce();
      await this.refresh(id);
    } catch (e) {
      this.fail(e);
    }
  }

  /** Reads a sampler's memory list (the active one without `id`). */
  async refresh(id?: number) {
    const s = id === undefined ? this.active : this.sampler(id);
    if (!s || s.status !== "connected") return;
    s.loading = true;
    try {
      s.memory = await api.memory(s.id);
      this.track(await api.samplerInfo(s.id));
      this.activity.set(s.id, await api.multiActivity(s.id));
      this.changed++;
    } catch (e) {
      this.fail(e);
    } finally {
      s.loading = false;
    }
  }
}

export const app = new AppState();
