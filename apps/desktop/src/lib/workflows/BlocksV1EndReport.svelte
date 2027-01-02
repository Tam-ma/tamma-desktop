<script lang="ts">
  import type { BlocksV1EndReportModel, WhoCheckedLink } from './blocks-v1';

  interface Props {
    report: BlocksV1EndReportModel;
    onOpenCheckText?: (link: WhoCheckedLink) => void;
    onDismiss?: () => void;
  }

  let { report, onOpenCheckText, onDismiss }: Props = $props();

  let outcomeLabel = $derived(
    report.outcome === 'broken_off' ? 'stopped early' : report.outcome.replaceAll('_', ' '),
  );
</script>

<section class="blocks-v1-end-report" data-testid="blocks-v1-end-report">
  <h3 data-testid="blocks-v1-end-outcome">Run {outcomeLabel}</h3>

  {#if report.partialSteps.length > 0}
    <div data-testid="blocks-v1-report-partials">
      <h4>Only a part</h4>
      <ul>
        {#each report.partialSteps as step (step)}
          <li>{step}</li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if report.missingSteps.length > 0}
    <div data-testid="blocks-v1-report-missing">
      <h4>Not done</h4>
      <ul>
        {#each report.missingSteps as step (step)}
          <li>{step}</li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if report.outsideChanges.length > 0}
    <div data-testid="blocks-v1-report-outside">
      <h4>Changed from outside</h4>
      <ul>
        {#each report.outsideChanges as item, idx (`${item}-${idx}`)}
          <li>{item}</li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if report.whoChecked.length > 0}
    <div data-testid="blocks-v1-report-who-checked">
      <h4>Who checked</h4>
      <ul>
        {#each report.whoChecked as link (`${link.checkStepId}-${link.versionShown}`)}
          <li>
            <button
              type="button"
              onclick={() => onOpenCheckText?.(link)}
              data-testid={`blocks-v1-check-link-${link.checkStepId}`}
              data-version={String(link.versionShown)}
              data-check-text-id={link.checkTextId}
            >
              {link.checkerLabel} ({link.status}, v{link.versionShown})
            </button>
          </li>
        {/each}
      </ul>
    </div>
  {/if}
  {#if onDismiss}
    <div class="blocks-v1-end-report-actions">
      <button
        type="button"
        onclick={onDismiss}
        data-testid="blocks-v1-end-report-dismiss"
      >
        Done
      </button>
    </div>
  {/if}
</section>
