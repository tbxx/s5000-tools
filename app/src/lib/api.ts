// Typed wrappers around the Tauri commands in src-tauri/src/commands.rs.
// Commands with an optional `sampler` act on the active sampler without one.
import { invoke } from "@tauri-apps/api/core";

export type Kind = "sample" | "program" | "multi";
export type Mode = "simulator" | "usb";

/** The active sampler, in the shape the other views use. */
export interface Info {
  name: string;
  os_version: string;
  wave_free: number;
  cpu_free: number;
  simulated: boolean;
}

export type Origin = { kind: "simulator" } | { kind: "usb"; key: string };

export interface SamplerMeta {
  id: number;
  /** "S5000" or "S6000". */
  product: string;
  name: string;
  /** "SIM 2", "USB 1-4": shown when several samplers are connected. */
  short_id: string;
  simulated: boolean;
  os_version: string;
  wave_free: number;
  cpu_free: number;
  status: "connected" | "lost";
  active: boolean;
}

/** "S5000 · USB 0b-120", as the sampler tree names it. */
export function usbLabel(d: UsbDevice): string {
  const product = d.label.match(/S[56]000/i)?.[0].toUpperCase() ?? "Sampler";
  return `${product} · USB ${d.key}`;
}

export interface UsbDevice {
  key: string;
  label: string;
  connected: number | null;
}

export interface Sample {
  index: number;
  name: string;
  channels: number;
  frames: number;
  sample_rate: number;
  bytes: number;
}

export interface Item {
  index: number;
  name: string;
  count: number;
}

export interface Memory {
  samples: Sample[];
  programs: Item[];
  multis: Item[];
}

export interface DiskInfo {
  handle: number;
  name: string;
  writable: boolean;
  kind: string;
}

export interface DiskFile {
  name: string;
  kind: Kind | "other";
  size: number | null;
}

export interface Listing {
  folders: string[];
  files: DiskFile[];
}

export interface Entry {
  name: string;
  path: string;
  kind: "dir" | Kind;
  size: number;
}

/** Where items live. */
export type Place =
  | { at: "memory"; sampler: number }
  | { at: "mac"; folder: string }
  | { at: "disk"; sampler: number; disk: number; path: string[] };

/** The item a transfer starts from. */
export type Source =
  | { at: "memory"; sampler: number; kind: Kind; name: string }
  | { at: "mac"; path: string }
  | { at: "disk"; sampler: number; disk: number; path: string[]; file: string }
  /** A folder, with its sub-folders: on the computer, or on a disk (`path` ends with its name). */
  | { at: "macfolder"; path: string }
  | { at: "diskfolder"; sampler: number; disk: number; path: string[] };

/** What a transfer moves: an item of a kind, or a whole folder. */
export type TransferKind = Kind | "folder";

/** The sampler a source is on; null for the computer. */
export function sourceSampler(s: Source): number | null {
  return s.at === "mac" || s.at === "macfolder" ? null : s.sampler;
}

export type Deps = { mode: "skip" } | { mode: "all" } | { mode: "only"; files: string[] };

export interface Request {
  source: Source;
  dest: Place;
  deps: Deps;
  replace: boolean;
}

/** One line of a transfer plan. */
export interface Line {
  kind: Kind;
  name: string;
  file: string;
  main: boolean;
  parent: string | null;
  found: boolean;
  exists: boolean;
  size: number | null;
}

export interface TransferResult {
  done: string[];
  skipped: string[];
  missing: string[];
  paths: string[];
}

export interface ProgressEvent {
  job: number;
  item: string;
  done: number;
  total: number | null;
  step: number;
  steps: number;
}

export interface Levels {
  inputs: number[];
  outputs: number[];
}

export interface ParamInfo {
  id: string;
  scope: "program" | "keygroup" | "zone" | "multi" | "multi_part";
  label: string;
  encoding: string | null;
  min: number | null;
  max: number | null;
  units: string | null;
  display_scale: number | null;
  options: string[] | null;
  index: [string, number, number] | null;
  in_file: boolean;
  writable: boolean;
  notes: string | null;
}

export type Values = Record<string, number>;

export interface ProgramView {
  name: string;
  values: Values;
  keygroups: { values: Values; zones: { sample: string | null; values: Values }[] }[];
}

/** A multi as read from its .akm: multi values and one entry per part (from part 1). */
export interface MultiView {
  name: string;
  values: Values;
  parts: { program: string | null; values: Values }[];
}

/** Values a saved multi lacks (multi number; mute and solo per part), read live. */
export interface MultiLive {
  values: Values;
  parts: Values[];
}

/** The multi a sampler is playing and how many voices each of its parts
 *  plays (index 0 = part 1), from its keep-alives. */
export interface Activity {
  /** Null outside Multi play mode, with no multis, or not yet known. */
  playing: string | null;
  /** Empty until the first keep-alive with counts. */
  voices: number[];
}

export interface Settings {
  folder?: string;
  deps?: boolean;
  replace?: boolean;
  mode?: Mode;
  /** Interface zoom (1 = 100%). */
  zoom?: number;
  /** Connect to samplers on USB automatically. */
  autoConnect?: "off" | "startup" | "always";
  /** Colour scheme (schemes.ts); none = follow the system. */
  colorScheme?: import("./schemes").SchemeId;
  /** Meter style (meters/styles.ts), peak hold, and the dBFS level at 0 VU. */
  meterStyle?: import("./meters/styles").MeterKind;
  meterPeakHold?: boolean;
  meterVuRef?: number;
  /** Show outputs 9-16 (they need the output expander board). */
  meterShowUpper?: boolean;
  /** The multi editor's view of the parts. */
  multiView?: "table" | "mixer" | "keys";
  /** The keyboard windows: the MIDI channel (0-15), the velocity, and
   *  whether the click's height sets the velocity. */
  midiChannel?: number;
  midiVelocity?: number;
  midiVelocityByHeight?: boolean;
  /** The keyboard windows' arpeggiator: on, mode, rate ("1/16"…), tempo
   *  (BPM), octaves, note length (% of a step) and latch. */
  arpOn?: boolean;
  arpMode?: "up" | "down" | "updown" | "played" | "random";
  arpRate?: string;
  arpTempo?: number;
  arpOctaves?: number;
  arpGate?: number;
  arpLatch?: boolean;
  /** Windows open besides the main one, reopened at startup. */
  windows?: { kind: import("./windows.svelte").WindowKind; item?: string }[];
}

type Id = number | undefined;

export const api = {
  samplers: () => invoke<SamplerMeta[]>("samplers"),
  usbDevices: () => invoke<UsbDevice[]>("usb_devices"),
  addSampler: (origin: Origin) => invoke<SamplerMeta>("add_sampler", { origin }),
  removeSampler: (id: number) => invoke<void>("remove_sampler", { id }),
  reconnectSampler: (id: number) => invoke<SamplerMeta>("reconnect_sampler", { id }),
  setActive: (id: number) => invoke<void>("set_active", { id }),
  samplerInfo: (id?: number) => invoke<SamplerMeta>("sampler_info", { id }),
  memory: (sampler?: number) => invoke<Memory>("memory", { sampler }),
  deleteItems: (sampler: Id, kind: Kind, names: string[]) => invoke<void>("delete_items", { sampler, kind, names }),
  rename: (sampler: Id, kind: Kind, name: string, newName: string) =>
    invoke<void>("rename_item", { sampler, kind, name, newName }),
  createProgram: (sampler: Id, name: string, keygroups: number) =>
    invoke<void>("create_program", { sampler, name, keygroups }),
  createMulti: (sampler: Id, name: string, parts: number) => invoke<void>("create_multi", { sampler, name, parts }),
  audition: (sampler: Id, name: string, play: boolean) => invoke<void>("audition", { sampler, name, play }),
  disks: (sampler: number) => invoke<DiskInfo[]>("disks", { sampler }),
  diskList: (sampler: number, disk: number, path: string[], sizes = true) =>
    invoke<Listing>("disk_list", { sampler, disk, path, sizes }),
  diskCreateFolder: (sampler: number, disk: number, path: string[], name: string) =>
    invoke<void>("disk_create_folder", { sampler, disk, path, name }),
  diskDelete: (sampler: number, disk: number, path: string[], files: string[], folders: string[]) =>
    invoke<void>("disk_delete", { sampler, disk, path, files, folders }),
  planTransfer: (source: Source, dest: Place) => invoke<Line[]>("plan_transfer", { source, dest }),
  transfer: (job: number, request: Request) => invoke<TransferResult>("transfer", { job, request }),
  dragFolder: () => invoke<string>("drag_folder"),
  /** macOS: starts a file-promise drag at the pointer; returns its token. */
  dragOutStart: (items: Source[], icon: number[]) => invoke<number>("drag_out_start", { items, icon }),
  /** The transfers for a promise drag finished (error = null) or failed ("cancelled" to drop quietly). */
  dragOutFinish: (token: number, error: string | null) => invoke<void>("drag_out_finish", { token, error }),
  listFolder: (path: string) => invoke<Entry[]>("list_folder", { path }),
  loadSettings: () => invoke<Settings | null>("load_settings"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  screen: () => invoke<ArrayBuffer>("screen"),
  press: (code: number) => invoke<void>("press", { code }),
  release: (code: number) => invoke<void>("release", { code }),
  wheel: (clicks: number) => invoke<void>("wheel", { clicks }),
  meters: () => invoke<Levels>("meters"),
  paramCatalog: () => invoke<ParamInfo[]>("param_catalog"),
  readProgram: (name: string) => invoke<ProgramView>("read_program", { name }),
  readProgramFile: (path: string) => invoke<ProgramView>("read_program_file", { path }),
  readLive: (program: string, keygroup: number) => invoke<Values>("read_live", { program, keygroup }),
  writeParam: (program: string, id: string, keygroup: number | null, selector: number | null, value: number) =>
    invoke<void>("write_param", { program, id, keygroup, selector, value }),
  multiCatalog: () => invoke<ParamInfo[]>("multi_catalog"),
  readMulti: (name: string) => invoke<MultiView>("read_multi", { name }),
  readMultiFile: (path: string) => invoke<MultiView>("read_multi_file", { path }),
  readMultiLive: (multi: string) => invoke<MultiLive>("read_multi_live", { multi }),
  /** `part` counts from 0; null for multi-level settings. */
  writeMultiParam: (multi: string, id: string, part: number | null, value: number) =>
    invoke<void>("write_multi_param", { multi, id, part, value }),
  midiSend: (sampler: number, msg: number[]) => invoke<void>("midi_send", { sampler, msg }),
  midiReleaseAll: () => invoke<void>("midi_release_all"),
  setPartProgram: (multi: string, part: number, program: string) =>
    invoke<void>("set_part_program", { multi, part, program }),
  multiActivity: (sampler: Id) => invoke<Activity>("multi_activity", { sampler }),
  /** Makes the sampler play this multi, in Multi play mode. */
  playMulti: (sampler: Id, multi: string) => invoke<void>("play_multi", { sampler, multi }),
};

/** Error text from a rejected command. */
export function message(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** Where a file goes in a sampler's memory, by its extension. */
export function kindOfFile(name: string): Kind | null {
  const ext = name.split(".").pop()?.toLowerCase();
  return ext === "wav" ? "sample" : ext === "akp" ? "program" : ext === "akm" ? "multi" : null;
}

export const extOf: Record<Kind, string> = { sample: "wav", program: "akp", multi: "akm" };

/** Calls `tick` repeatedly, at most every `ms`, until the returned stop function is called. */
export function poll(ms: number, tick: () => Promise<void>): () => void {
  let stopped = false;
  (async () => {
    while (!stopped) {
      const start = performance.now();
      try {
        await tick();
      } catch {
        // A failed poll is retried on the next tick; the status bar shows connection loss.
      }
      const wait = ms - (performance.now() - start);
      if (wait > 0) await new Promise((r) => setTimeout(r, wait));
    }
  })();
  return () => {
    stopped = true;
  };
}
