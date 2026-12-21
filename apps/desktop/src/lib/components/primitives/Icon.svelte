<!--
  Crisp inline SVG stroke icons (24×24 grid, currentColor, no icon font, no
  network, never emoji). Base geometry follows the Lucide icon set (ISC
  License, https://lucide.dev/license); the Quiet Studio set (orc, usage,
  pane toggles, …) is bespoke. Pane toggles carry a fill region (`f`) drawn
  only when `filled` — the pane is open. Decorative by default: pair with a
  visible label or an aria-label on the control.
-->
<script lang="ts" module>
  type Shape = { d: string } | { c: [number, number, number] } | { r: [number, number, number, number, number] } | { f: string } | { dot: [number, number, number] };

  const rect = (x: number, y: number, w: number, h: number, rx = 2): Shape => ({ r: [x, y, w, h, rx] });
  const circle = (cx: number, cy: number, r: number): Shape => ({ c: [cx, cy, r] });
  const p = (d: string): Shape => ({ d });
  /** Fill region, painted only when the icon is `filled` (pane open). */
  const fill = (d: string): Shape => ({ f: d });
  /** Solid dot (always filled). */
  const dot = (cx: number, cy: number, r: number): Shape => ({ dot: [cx, cy, r] });

  export const ICONS = {
    // -- Quiet Studio bespoke set ------------------------------------------------
    orc: [circle(12, 12, 3.2), p("M19.97 7.4A9.2 4.2 -30 1 1 4.03 16.6A9.2 4.2 -30 1 1 19.97 7.4"), dot(19.9, 7.4, 1.4)],
    usage: [p("M3 12a9 9 0 1 1 18 0"), p("M12 12l4.5-4.5"), dot(12, 12, 1.3), p("M5 17h3M16 17h3M10 20h4")],
    tasks: [p("m3 17 2 2 4-4"), p("m3 7 2 2 4-4"), p("M13 6h8M13 12h8M13 18h8")],
    sbLeft: [fill("M9 4H5.5A2.5 2.5 0 0 0 3 6.5v11A2.5 2.5 0 0 0 5.5 20H9z"), rect(3, 4, 18, 16, 2.5), p("M9 4v16")],
    sbRight: [fill("M15 4h3.5A2.5 2.5 0 0 1 21 6.5v11a2.5 2.5 0 0 1-2.5 2.5H15z"), rect(3, 4, 18, 16, 2.5), p("M15 4v16")],
    sbBottom: [fill("M3 14h18v3.5a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5z"), rect(3, 4, 18, 16, 2.5), p("M3 14h18")],
    zen: [p("M8 3H5a2 2 0 0 0-2 2v3M16 3h3a2 2 0 0 1 2 2v3M8 21H5a2 2 0 0 1-2-2v-3M16 21h3a2 2 0 0 0 2-2v-3"), circle(12, 12, 2.6)],
    sun: [circle(12, 12, 4), p("M12 2.5v2M12 19.5v2M4.6 4.6 6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4")],
    moon: [p("M20.5 14.5A8.5 8.5 0 1 1 9.5 3.5a6.6 6.6 0 0 0 11 11z")],
    dollar: [p("M12 2.5v19"), p("M17 6H9.5a3.5 3.5 0 0 0 0 7h5a3.5 3.5 0 0 1 0 7H6")],
    cpu: [rect(5, 5, 14, 14, 2.5), rect(9, 9, 6, 6, 1), p("M9 2v3M15 2v3M9 19v3M15 19v3M2 9h3M2 15h3M19 9h3M19 15h3")],
    clock: [circle(12, 12, 9), p("M12 7v5l3 2")],
    route: [circle(6, 19, 2.5), p("M8.5 19H17a3.5 3.5 0 0 0 0-7H7a3.5 3.5 0 0 1 0-7h8.5"), circle(18, 5, 2.5)],
    server: [rect(3, 4, 18, 7, 2), rect(3, 13, 18, 7, 2), p("M7 7.5h.01M7 16.5h.01")],
    ticket: [p("M3 8.5V7a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v1.5a2.5 2.5 0 0 0 0 5V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-1.5a2.5 2.5 0 0 0 0-5z"), p("M14 5v14")],
    threads: [p("M5 3v12a4 4 0 0 0 4 4h10"), p("M5 7a4 4 0 0 0 4 4h10")],
    fork: [circle(6, 5, 2.5), circle(18, 5, 2.5), circle(12, 19, 2.5), p("M6 7.5v1a3 3 0 0 0 3 3h6a3 3 0 0 0 3-3v-1"), p("M12 11.5v5")],
    merge: [circle(6, 5, 2.5), circle(6, 19, 2.5), circle(18, 12, 2.5), p("M6 7.5v9"), p("M6 7.5a8 8 0 0 0 9.5 4.5")],
    stop: [rect(5, 5, 14, 14, 2.5)],
    shield: [p("M12 3 4.5 6v6c0 4.4 3.2 7.8 7.5 9 4.3-1.2 7.5-4.6 7.5-9V6z")],
    key: [circle(8, 15, 4), p("m10.8 12.2 9.2-9.2"), p("m17 6 3 3"), p("m14.5 8.5 2 2")],
    upload: [p("M12 15V3"), p("m7 8 5-5 5 5"), p("M5 15v3.5A2.5 2.5 0 0 0 7.5 21h9a2.5 2.5 0 0 0 2.5-2.5V15")],
    eyeOff: [p("M10.7 5.1A10 10 0 0 1 12 5c7 0 10 7 10 7a13.2 13.2 0 0 1-1.7 2.7"), p("M6.6 6.6A13.5 13.5 0 0 0 2 12s3 7 10 7a9.7 9.7 0 0 0 5.4-1.6"), p("M9.9 9.9a3 3 0 0 0 4.2 4.2"), p("m2 2 20 20")],
    chart: [p("M3 3v18h18"), p("m7 15 4-4 3 3 5-6")],
    corner: [p("M5 4v7a4 4 0 0 0 4 4h11"), p("m16 11 4 4-4 4")],
    // -- Base set -----------------------------------------------------------------
    settings: [
      p("M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"),
      circle(12, 12, 3),
    ],
    gauge: [p("m12 14 4-4"), p("M3.34 19a10 10 0 1 1 17.32 0")],
    pin: [p("M12 17v5"), p("M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16h14v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z")],
    kanban: [rect(3, 3, 18, 18), p("M8 7v7"), p("M12 7v4"), p("M16 7v9")],
    book: [
      p("M12 7v14"),
      p("M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3z"),
    ],
    inbox: [
      p("M22 12h-6l-2 3h-4l-2-3H2"),
      p("M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"),
    ],
    panelLeft: [rect(3, 3, 18, 18), p("M9 3v18")],
    panelRight: [rect(3, 3, 18, 18), p("M15 3v18")],
    panelBottom: [rect(3, 3, 18, 18), p("M3 15h18")],
    focus: [p("M3 7V5a2 2 0 0 1 2-2h2"), p("M17 3h2a2 2 0 0 1 2 2v2"), p("M21 17v2a2 2 0 0 1-2 2h-2"), p("M7 21H5a2 2 0 0 1-2-2v-2"), circle(12, 12, 3)],
    x: [p("M18 6 6 18"), p("m6 6 12 12")],
    check: [p("M20 6 9 17l-5-5")],
    checkCircle: [circle(12, 12, 10), p("m9 12 2 2 4-4")],
    chevronDown: [p("m6 9 6 6 6-6")],
    chevronRight: [p("m9 18 6-6-6-6")],
    chevronUp: [p("m18 15-6-6-6 6")],
    arrowLeft: [p("m12 19-7-7 7-7"), p("M19 12H5")],
    arrowRight: [p("M5 12h14"), p("m12 5 7 7-7 7")],
    arrowUp: [p("m5 12 7-7 7 7"), p("M12 19V5")],
    arrowDown: [p("M12 5v14"), p("m19 12-7 7-7-7")],
    external: [p("M15 3h6v6"), p("M10 14 21 3"), p("M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6")],
    branch: [p("M6 3v12"), circle(18, 6, 3), circle(6, 18, 3), p("M18 9a9 9 0 0 1-9 9")],
    pr: [circle(18, 18, 3), circle(6, 6, 3), p("M13 6h3a2 2 0 0 1 2 2v7"), p("M6 9v12")],
    flag: [p("M4 15s1-1 4-1 5 2 8 2 4-1 4-1V3s-1 1-4 1-5-2-8-2-4 1-4 1z"), p("M4 22v-7")],
    split: [rect(3, 3, 18, 18), p("M12 3v18")],
    maximize: [p("M15 3h6v6"), p("M9 21H3v-6"), p("M21 3l-7 7"), p("M3 21l7-7")],
    minimize: [p("M4 14h6v6"), p("M20 10h-6V4"), p("M14 10l7-7"), p("M3 21l7-7")],
    send: [
      p("M14.536 21.686a.5.5 0 0 0 .937-.024l6.5-19a.496.496 0 0 0-.635-.635l-19 6.5a.5.5 0 0 0-.024.937l7.93 3.18a2 2 0 0 1 1.112 1.11z"),
      p("m21.854 2.147-10.94 10.939"),
    ],
    sparkles: [
      p("M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z"),
      p("M20 3v4"),
      p("M22 5h-4"),
    ],
    play: [p("M6 3l14 9-14 9V3z")],
    rotateCcw: [p("M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"), p("M3 3v5h5")],
    undo: [p("M9 14 4 9l5-5"), p("M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5 5.5 5.5 0 0 1-5.5 5.5H11")],
    refresh: [p("M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"), p("M21 3v5h-5"), p("M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"), p("M8 16H3v5")],
    globe: [circle(12, 12, 10), p("M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"), p("M2 12h20")],
    smartphone: [rect(5, 2, 14, 20), p("M12 18h.01")],
    tablet: [rect(4, 2, 16, 20), p("M12 18h.01")],
    monitor: [rect(2, 3, 20, 14), p("M8 21h8"), p("M12 17v4")],
    fileDiff: [p("M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"), p("M9 10h6"), p("M12 13V7"), p("M9 17h6")],
    lock: [rect(3, 11, 18, 11), p("M7 11V7a5 5 0 0 1 10 0v4")],
    zap: [p("M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z")],
    swap: [p("M8 3 4 7l4 4"), p("M4 7h16"), p("m16 21 4-4-4-4"), p("M20 17H4")],
    layers: [
      p("m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z"),
      p("m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65"),
      p("m22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65"),
    ],
    activity: [p("M22 12h-4l-3 9L9 3l-3 9H2")],
    power: [p("M12 2v10"), p("M18.4 6.6a9 9 0 1 1-12.77.04")],
    alert: [p("m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"), p("M12 9v4"), p("M12 17h.01")],
    plus: [p("M5 12h14"), p("M12 5v14")],
    search: [circle(11, 11, 8), p("m21 21-4.3-4.3")],
    target: [circle(12, 12, 10), circle(12, 12, 6), circle(12, 12, 2)],
    message: [p("M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z")],
    code: [p("m16 18 6-6-6-6"), p("m8 6-6 6 6 6")],
    sliders: [p("M21 4h-7"), p("M10 4H3"), p("M21 12h-9"), p("M8 12H3"), p("M21 20h-5"), p("M12 20H3"), p("M14 2v4"), p("M8 10v4"), p("M16 18v4")],
    command: [p("M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3")],
    paperclip: [p("m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48")],
    at: [circle(12, 12, 4), p("M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8")],
    slash: [p("M22 2 2 22")],
    circleDashed: [
      p("M10.1 2.182a10 10 0 0 1 3.8 0"),
      p("M13.9 21.818a10 10 0 0 1-3.8 0"),
      p("M17.609 3.721a10 10 0 0 1 2.69 2.7"),
      p("M2.182 13.9a10 10 0 0 1 0-3.8"),
      p("M20.279 17.609a10 10 0 0 1-2.7 2.69"),
      p("M21.818 10.1a10 10 0 0 1 0 3.8"),
      p("M3.721 6.391a10 10 0 0 1 2.7-2.69"),
      p("M6.391 20.279a10 10 0 0 1-2.69-2.7"),
    ],
    terminal: [p("m4 17 6-6-6-6"), p("M12 19h8")],
    info: [circle(12, 12, 9), p("M12 16v-4"), p("M12 8h.01")],
    link: [p("M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"), p("M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71")],
    image: [rect(3, 3, 18, 18, 2), circle(9, 9, 2), p("m21 15-3.09-3.09a2 2 0 0 0-2.82 0L6 21")],
    languages: [p("m5 8 6 6"), p("m4 14 6-6 2-3"), p("M2 5h12"), p("M7 2h1"), p("m22 22-5-10-5 10"), p("M14 18h6")],
    vote: [p("m9 12 2 2 4-4"), p("M5 7c0-1.1.9-2 2-2h10a2 2 0 0 1 2 2v12H5V7Z"), p("M22 19H2")],
  } satisfies Record<string, Shape[]>;

  export type IconName = keyof typeof ICONS;
</script>

<script lang="ts">
  let {
    name,
    size = 18,
    stroke = 1.75,
    filled = false,
    class: klass = "",
    title = undefined,
  }: { name: IconName; size?: number; stroke?: number; filled?: boolean; class?: string; title?: string } = $props();

  const shapes = $derived(ICONS[name] as Shape[]);
</script>

<svg
  xmlns="http://www.w3.org/2000/svg"
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width={stroke}
  stroke-linecap="round"
  stroke-linejoin="round"
  class="shrink-0 {klass}"
  aria-hidden={title ? undefined : "true"}
  role={title ? "img" : undefined}
  aria-label={title}
  data-icon={name}
  data-filled={filled ? "true" : undefined}
>
  {#each shapes as s, i (i)}
    {#if "d" in s}
      <path d={s.d} />
    {:else if "f" in s}
      {#if filled}<path d={s.f} fill="currentColor" fill-opacity="0.32" stroke="none" />{/if}
    {:else if "dot" in s}
      <circle cx={s.dot[0]} cy={s.dot[1]} r={s.dot[2]} fill="currentColor" stroke="none" />
    {:else if "c" in s}
      <circle cx={s.c[0]} cy={s.c[1]} r={s.c[2]} />
    {:else}
      <rect x={s.r[0]} y={s.r[1]} width={s.r[2]} height={s.r[3]} rx={s.r[4]} />
    {/if}
  {/each}
</svg>
