<script lang="ts">
  type Tone = "running" | "waiting" | "error" | "idle" | "done";
  let { tone, label }: { tone: Tone; label: string } = $props();
  // Quiet Studio: green pulses while running, amber waits, red blocks, accent = done.
  const color: Record<Tone, string> = {
    running: "bg-ok sdot-pulse",
    waiting: "bg-warn",
    error: "bg-danger",
    idle: "bg-dim",
    done: "bg-accent",
  };
</script>

<span class="inline-block size-2 shrink-0 rounded-full {color[tone]}" role="img" aria-label={label} title={label}></span>

<style>
  :global(.sdot-pulse) {
    animation: sdot-pulse 2.2s infinite;
  }
  @keyframes sdot-pulse {
    0% {
      box-shadow: 0 0 0 0 color-mix(in srgb, var(--color-ok) 50%, transparent);
    }
    70% {
      box-shadow: 0 0 0 5px transparent;
    }
    100% {
      box-shadow: 0 0 0 0 transparent;
    }
  }
</style>
