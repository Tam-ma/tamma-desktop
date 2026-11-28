<script lang="ts">
  type Tone = "running" | "waiting" | "error" | "idle" | "done";
  let { tone, label }: { tone: Tone; label: string } = $props();
  const color: Record<Tone, string> = {
    running: "bg-ok",
    waiting: "bg-warn",
    error: "bg-danger",
    idle: "bg-muted/50",
    done: "bg-muted",
  };
</script>

<span class="inline-block size-2 shrink-0 rounded-full {color[tone]}" role="img" aria-label={label} title={label}></span>
