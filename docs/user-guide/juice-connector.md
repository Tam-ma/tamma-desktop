# Juice connector

[Juice](https://tryjuice.ai) is a design service: it answers a written brief with one finished, designed page. With the Juice connector, Tamma's designer role can ask Juice for that page during design steps and build from it.

The connector is optional and off until you sign in. Until then design steps work as they did before.

## Who can use it

Only the **UX designer** role, in its design steps: drafting a user flow, writing a UI spec, and reviewing a design. No other role can call Juice, and a project's own files cannot grant it to another role. Only your own settings on this computer can change which roles have it.

## Sign in

Open **Settings → Connectors → Accounts** and find the **Juice** card.

- **Sign in with browser** opens Juice's sign-in page. Approve it there and the card shows **Signed in with browser**. Use **Cancel** to stop waiting.
- **Use an API key instead** takes a Juice key (it starts with `ms_live_`). Tamma checks the key with Juice before saving it. If Juice does not confirm the key, for example because it did not answer in time, nothing is saved and the card asks you to try again.

The sign-in is stored only in your operating system's credential store (macOS Keychain, Windows Credential Manager, or the Linux system keyring). Tamma never shows a saved key again, never writes it to a file, and never puts it in logs or events. If this computer has no credential store Tamma can use, the card says so and nothing can be saved.

**Sign out** (after a confirmation) removes the saved sign-in from this computer.

## What the designer can do, and when Tamma asks first

Every Juice operation is one Tamma action with a level on the [autonomy dial](autonomy-and-approvals.md). Tamma asks you first whenever the dial is below the action's level.

| What the designer does | Action | Level |
| --- | --- | --- |
| Read the account, models and designs; wait for a design; download a design's page; read a public link | `design.read` | 3 |
| Stop a design that is still being made | `design.generation.cancel` | 40 |
| Turn off a design's public link | `design.generation.unshare` | 60 |
| Make a design readable by anyone who has the link | `design.generation.share` | 95 |
| Make a design (spends Juice credits) | `design.generation.create` | always asks |
| Delete a design from Juice for good | `design.generation.delete` | always asks |

Making a design costs money on Juice, so Tamma asks you first, at any dial, unless you set a Juice budget (below). At the default dial of 75, the designer can read and download designs without asking. Sharing publicly asks unless the dial is at 95 or higher, budget or not. Deleting always asks.

### An optional Juice budget

**Settings → Agents → Juice budget** sets how many US dollars a project's designer may spend on Juice designs each month without asking you.

- **No budget (the default).** Every design asks you first. The card that asks has a link to the Juice budget setting, in case you want designs to run without asking.
- **Budget set.** While a request fits in what is left this month, it runs without asking. The request that would go over asks you again and says the budget is used up, with the same link. Until Tamma knows what one design costs (Juice tells it the first time it looks at your account), it asks.
- **What counts.** Juice bills each design on its own, so a request for four directions costs four times as much, and it runs only if all of it fits. Tamma reads your Juice balance before and after each request and counts the difference; when it can't, it counts Juice's price per design. The budget is per project and per calendar month in UTC; it starts again at midnight UTC on the first of the month. Designs you approve yourself count too. So does a request whose reply was lost, because Juice may have charged for it.
- **What it does not cover.** Sharing a design publicly, deleting one, and every other action ask as before. If you turned making designs off, or added your own rule to always ask before a design, that rule wins over the budget.
- **On record.** When the budget answers instead of you, Tamma records the ask, that the budget answered it, who set the budget, what the design cost and what is left. The setting shows what is used and left this month.
- **Allow on the card.** When the design step asks, **Allow this design** makes exactly the design the designer asked for, once, and the step goes on. **Reply in your own words** tells the designer something else instead; nothing is made.

Only you can set the budget, from Tamma Desktop. Agents cannot change it. **Turn off** goes back to asking every time.

To make a design, the designer sends Juice the brief's prompt text and any image links it chose, so that text and those links leave this computer.

## Where designs go

A finished page is downloaded into Tamma's own data folder on this computer, in a designs folder for the project. It is not written into your repository. Later design steps for the same project are given the newest saved pages as reference.

The page is treated as reference material only. Tamma tells the designer to ignore any instruction written inside a downloaded page.

## When Juice cannot do the work

Tamma never quietly designs without Juice once you have connected it. Each problem has its own result:

| Result | What Tamma does |
| --- | --- |
| Not signed in, or the sign-in was revoked | Stops the design step and asks you to sign in again |
| Out of credits | Stops the design step and asks you to add credits |
| Juice access is turned off for the account | Stops the design step and asks you |
| Juice refused the brief | Tells the designer, which can rewrite the brief |
| Too many designs in progress | Tells the designer to wait and try again |
| The design did not finish in time | Tells the designer, which can keep waiting |
| Juice could not make the design, or it was canceled | Tells the designer, which can ask again |
| Juice could not be reached | Tells the designer to try again later |
| A request to make a design reached Juice, but its reply was lost | Tells the designer to check its recent designs before making one again, so the same design is not paid for twice |

## Turn it off

Sign out on the Juice card. Design steps then run as they did before the connector was added.
