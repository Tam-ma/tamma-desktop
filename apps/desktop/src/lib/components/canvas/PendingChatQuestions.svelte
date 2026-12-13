<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { openChatQuestion } from "../../threads/navigate";
  import Icon from "../primitives/Icon.svelte";
</script>

{#each daemon.pendingQuestions as question (question.id)}
  <button
    type="button"
    class="card flex flex-col gap-2 p-3 text-start text-sm hover:bg-surface-2"
    onclick={() => openChatQuestion(question.projectId, question.id)}
  >
    <span class="flex w-full items-center gap-1.5 text-xs font-medium text-warn">
      <Icon name="message" size={14} /><span class="truncate">{question.projectName}</span>
    </span>
    <span class="line-clamp-3 break-words whitespace-pre-wrap">{question.text}</span>
    <span class="text-xs font-medium text-accent">{i18n.t("reading.replyInChat")}</span>
  </button>
{/each}
