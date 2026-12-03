# Tamma AI

Tamma AI is an optional online planning service. It plans multi-step work one step at a time. Your coding tools still run on your computer.

You can use Tamma without Tamma AI. Choose **On this computer** to plan and run locally with your own coding-tool subscriptions.

## Set it up

Open **Settings → Tamma AI account**:

1. Choose **Tamma AI**.
2. Sign in with an account that includes the feature.
3. Connect this computer.
4. Enter the workflow, title, and any optional summary or labels, then confirm what will be sent.

You can refresh or cancel a run from the same page.

## Choose the engine

Tamma AI has two engines: the full Tamma AI, and Tamma AI Lite, which runs a smaller set of workflows.

- A free plan always uses Lite.
- A paid plan uses the full Tamma AI unless you choose Lite in **Settings → Tamma AI account → Engine**. Without Desktop, while an unattended folder's setup is open, run `tamma unattended engine lite|full`.

The choice applies to runs you start afterwards; a run already started stays on its engine. Tamma AI Lite does not gather requirements, so with Lite they are gathered on this computer. Work that follows a requirements run gathered by the full Tamma AI stays on the full Tamma AI. GitHub updates use the full Tamma AI, so a paid plan that chose Lite links this computer to both. Each run records `TAMMA_AI.RUN.ENGINE` once, with its run id, workflow id and engine only; the steps a run starts use the same engine.

## Privacy

Only if you turn on Tamma AI and agree, your computer sends it: your request (what you type or paste, with the first 256 characters as its title and up to 4,000 more as its summary, plus any labels); whether each step's tests, lint and review passed; the type, SHA-256 fingerprint and size of what each step produced, never its content; short step labels and reason codes from a fixed list; random identifiers (for your computer, its signing key, each request and run, and the playbook used); the time of each request; the app version; and a device name ("Tamma Desktop" unless you choose another).

Before sending, the app replaces recognisable credentials (such as API keys and tokens) with [REDACTED], always replaces your own home folder with ~, and removes other people's user names from home-folder paths it recognises.

Tamma AI never reads your code or files. It never receives your repository, files, diffs, the output of your AI tools or your computer's name. Anything you type or paste into a request, including file paths, is sent with it after the clean-up described above. See the [privacy policy](https://tamma.dev/privacy).

## Coming in v0.1.10

You will be able to start Tamma AI from the message box. The first use will show a one-time data notice.
