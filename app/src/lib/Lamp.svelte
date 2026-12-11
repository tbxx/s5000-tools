<script module lang="ts">
  // How busy a part is, as the lamp's colour: green for one voice, paling
  // to white as the voices double, reaching it at 16 or more.
  const WHITE_AT = 16;

  /** The lamp colour for a voice count; null when nothing plays. */
  export function lampColor(voices: number): string | null {
    if (voices <= 0) return null;
    const white = Math.round(Math.min(1, Math.log2(voices) / Math.log2(WHITE_AT)) * 100);
    return white === 0 ? "var(--ok)" : `color-mix(in oklch, var(--ok), #ffffff ${white}%)`;
  }
</script>

<script lang="ts">
  // A part's activity LED, as on a mixing desk: lit while the sampler plays
  // voices on the part, brighter as it plays more. Decorative; the count is
  // in the tooltip.
  let { voices, title }: { voices: number; title?: string } = $props();
  const color = $derived(lampColor(voices));
</script>

<span
  class="lamp"
  class:on={color !== null}
  style:--lamp={color}
  aria-hidden="true"
  title={title ?? (voices === 1 ? "1 voice playing" : `${voices} voices playing`)}
></span>

<style>
  .lamp {
    display: inline-block;
    flex: none;
    width: 8px;
    height: 8px;
    box-sizing: border-box;
    border-radius: 50%;
    border: 1px solid var(--rule-soft);
    vertical-align: middle;
  }
  /* The rim is the colour darkened (or lightened, on dark schemes) a
     little, so a white lamp still shows on a white page. */
  .lamp.on {
    background: var(--lamp);
    border-color: color-mix(in oklch, var(--lamp) 70%, var(--text));
  }
</style>
