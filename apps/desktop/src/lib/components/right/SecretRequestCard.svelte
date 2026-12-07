<!--
  SecretRequestCard: a private "Needs you" card for a secret an agent asked for.
  The person types the value here (never in chat), or points at a 1Password item.
  The value goes to Tamma once; the agent never sees it, and nothing here reads it back.
  Saving to GitHub, Cloudflare, the keychain or a project file always asks first.
-->
<script lang="ts">
  import { describeDestination, looksLikeOnePasswordReference, type SecretRequestItem } from "../../secrets/secrets";
  import { daemon } from "../../stores/daemon.svelte";
  import { plainText } from "../../text-entry";
  import Icon from "../primitives/Icon.svelte";

  let { request }: { request: SecretRequestItem } = $props();

  let value = $state("");
  let reference = $state("");
  let useOnePassword = $state(false);
  let addToGitignore = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  const failure = $derived(request.failure ?? null);

  const who = $derived(request.role ? `The ${request.role} agent` : "An agent");
  const where = $derived(request.destination ? describeDestination(request.destination) : null);
  const needsGitignore = $derived(request.destination?.target === "file" && request.fileIgnored === false);
  const approving = $derived(request.kind === "approve_save");
  const canSubmit = $derived(
    !busy &&
      (approving || (useOnePassword ? looksLikeOnePasswordReference(reference) : value.trim().length > 0)) &&
      (!needsGitignore || addToGitignore),
  );

  function clear() {
    value = "";
    reference = "";
  }

  async function submit() {
    if (!canSubmit) return;
    busy = true;
    error = null;
    try {
      const answer = approving
        ? ({ approve: true, addToGitignore } as const)
        : useOnePassword
          ? { provider: "one_password", reference: reference.trim(), addToGitignore }
          : { value, addToGitignore };
      clear();
      // A failed save keeps this card on screen (with its message) until it is dismissed.
      await daemon.answerSecretRequest(request.id, answer);
    } catch (e) {
      error = e instanceof Error ? e.message : "The secret could not be sent.";
    } finally {
      clear();
      busy = false;
    }
  }

  async function decline() {
    busy = true;
    clear();
    try {
      await daemon.answerSecretRequest(request.id, { decline: true });
    } catch (e) {
      error = e instanceof Error ? e.message : "Could not close this request.";
    } finally {
      busy = false;
    }
  }
</script>

<section class="flex flex-col gap-2 rounded-lg border border-warning/40 bg-raised p-3 text-xs" aria-label="Secret request" data-testid="secret-request-card">
  <header class="flex items-center gap-2">
    <Icon name="lock" size={14} class="text-warning" />
    <p class="font-medium text-fg">{request.label}</p>
    <span class="ml-auto rounded bg-warning/15 px-1.5 py-0.5 text-[10px] font-medium text-warning">{failure ? "Not saved" : "Needs you"}</span>
  </header>
  {#if failure}
    <p class="text-danger" role="alert">{failure}</p>
    <p class="text-muted">The agent was told it wasn't saved and can ask again.</p>
    <button type="button" data-testid="secret-request-dismiss-{request.id}" class="btn btn-sm self-start" onclick={() => daemon.dismissSecretRequest(request.id)}>Dismiss</button>
  {:else}
  <p class="text-muted">{who} asked for this. {request.reason}</p>
  {#if where}
    <p class="text-fg">{approving ? "Save it as" : "It will be saved as"} {where}. The agent won't see it.</p>
  {:else if request.delivery === "file"}
    <p class="text-muted">The agent gets a private file it can use once; Tamma deletes it right after.</p>
  {:else}
    <p class="text-muted">The agent gets a one-time handle, never the value.</p>
  {/if}
  {#if request.url}
    <a data-testid="secret-request-source-{request.id}" class="btn btn-sm btn-ghost self-start" href={request.url} target="_blank" rel="noreferrer noopener"><Icon name="external" size={12} />Where to get it</a>
  {/if}

  {#if !approving}
    {#if useOnePassword}
      <label class="flex flex-col gap-1">
        <span class="text-muted">1Password item</span>
        <input data-testid="secret-request-reference-{request.id}" {...plainText} class="field h-8 font-mono text-xs" placeholder="op://vault/item/field" autocomplete="off" bind:value={reference} />
      </label>
    {:else}
      <label class="flex flex-col gap-1">
        <span class="text-muted">Secret</span>
        <input data-testid="secret-request-value-{request.id}" {...plainText}
          type="password"
          class="field h-8 font-mono text-xs"
          placeholder={request.placeholder ?? "Paste it here"}
          autocomplete="off"
          aria-label={request.label}
          bind:value
          onkeydown={(e) => {
            if (e.key === "Enter") void submit();
          }}
        />
      </label>
    {/if}
    <button type="button" data-testid="secret-request-provider-{request.id}" class="btn btn-sm btn-ghost self-start" onclick={() => { useOnePassword = !useOnePassword; clear(); }}>
      {useOnePassword ? "Type it instead" : "Use a 1Password item instead"}
    </button>
  {/if}

  {#if needsGitignore}
    <label class="flex items-start gap-2 text-fg">
      <input type="checkbox" data-testid="secret-request-gitignore-{request.id}" bind:checked={addToGitignore} />
      <span>Also add {request.destination?.path} to .gitignore so it is never committed. It isn't ignored yet, so Tamma won't write it otherwise.</span>
    </label>
  {/if}

  {#if error}<p class="text-danger" role="alert">{error}</p>{/if}

  <div class="flex gap-2">
    <button type="button" data-testid="secret-request-submit-{request.id}" class="btn btn-sm btn-primary" disabled={!canSubmit} onclick={() => void submit()}>
      {approving ? "Save it" : where ? "Save" : "Send to the agent"}
    </button>
    <button type="button" data-testid="secret-request-decline-{request.id}" class="btn btn-sm" disabled={busy} onclick={() => void decline()}>Not now</button>
  </div>
  {/if}
</section>
