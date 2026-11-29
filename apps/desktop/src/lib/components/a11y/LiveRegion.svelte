<!--
  The app's two ARIA live regions (D6-6 AC4): polite for engine-state
  transitions, assertive only for decision-required and errors. Text comes
  from the 3-verbosity announcer, already deduped and rate-limited.
-->
<script lang="ts">
  import { announcer } from "../../a11y/announcer.svelte";
</script>

<div class="sr-only" aria-live="polite" aria-atomic="true" role="status" data-testid="live-polite">{announcer.polite}</div>
<div class="sr-only" aria-live="assertive" aria-atomic="true" role="alert" data-testid="live-assertive">{announcer.assertive}</div>
