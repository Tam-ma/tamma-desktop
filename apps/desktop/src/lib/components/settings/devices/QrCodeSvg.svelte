<!--
  Crisp inline SVG QR code renderer backed by Project Nayuki's MIT-licensed
  encoder (`lib/devices/qrcodegen.ts`). Always renders high-contrast black
  modules on a pure white quiet zone so phone cameras scan reliably in dark,
  light, and high-contrast themes.
-->
<script lang="ts">
  import { QrCode } from "../../../devices/qrcodegen";

  let {
    value,
    size = 188,
    level = "M",
    margin = 2,
    label,
    class: klass = "",
  }: {
    value: string;
    size?: number;
    level?: "L" | "M" | "Q" | "H";
    margin?: number;
    label: string;
    class?: string;
  } = $props();

  const ECC = {
    L: QrCode.Ecc.LOW,
    M: QrCode.Ecc.MEDIUM,
    Q: QrCode.Ecc.QUARTILE,
    H: QrCode.Ecc.HIGH,
  } as const;

  const encoded = $derived.by(() => {
    const qr = QrCode.encodeText(value, ECC[level]);
    const commands: string[] = [];
    for (let y = 0; y < qr.size; y += 1) {
      let runStart = -1;
      for (let x = 0; x <= qr.size; x += 1) {
        const dark = x < qr.size && qr.getModule(x, y);
        if (dark) {
          if (runStart === -1) runStart = x;
          continue;
        }
        if (runStart === -1) continue;
        commands.push(`M${runStart + margin} ${y + margin}h${x - runStart}v1H${runStart + margin}z`);
        runStart = -1;
      }
    }
    return {
      viewBoxSize: qr.size + margin * 2,
      path: commands.join(""),
      modules: qr.size,
    };
  });
</script>

<svg
  xmlns="http://www.w3.org/2000/svg"
  viewBox="0 0 {encoded.viewBoxSize} {encoded.viewBoxSize}"
  width={size}
  height={size}
  shape-rendering="crispEdges"
  role="img"
  aria-label={label}
  data-testid="pairing-qr-svg"
  data-qr-modules={encoded.modules}
  class="block shrink-0 {klass}"
>
  <title>{label}</title>
  <rect width={encoded.viewBoxSize} height={encoded.viewBoxSize} fill="#ffffff" />
  <path d={encoded.path} fill="#000000" />
</svg>
