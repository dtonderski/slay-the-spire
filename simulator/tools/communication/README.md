# Real-game collection

Use the CommunicationMod bridge for real-game control. Run commands from the
repository root. Collect once, [verify separately](../../README.md#replay),
then review provenance before manual promotion. Preserve every capture.

## Setup

- [CommunicationMod](https://github.com/ForgottenArbiter/CommunicationMod)
  requires Slay the Spire, ModTheSpire and BaseMod. Supply their JARs in
  `simulator/mods/lib/` as specified in the [POM](../../mods/CommunicationMod/pom.xml).
  Build with `(cd simulator/mods/CommunicationMod && mvn clean package)`.
  Clean builds prevent retired patch classes from surviving in the JAR.
- Install the JAR in the game's mods directory. Configure its external process
  to run Node with the absolute path to [trace_client.js](trace_client.js).
  Keep stdout for the protocol. The bridge writes JSONL and session state.
- [Abandon control](../../mods/abandon-run-control/install.ps1) exposes
  `playtime_seconds` for Secret Portal and a manual abandon command.
  [Verification bootstrap](../../mods/verification-bootstrap/install.ps1)
  adds `START_VERIFY`, overriding both HP values once before publication.
  These are instrumented starts. Both PowerShell scripts accept `-NoInstall`.
- For manual control run `npm --prefix simulator/tools/communication/trace_ui start`
  and open `http://127.0.0.1:8787`. `STS_BRIDGE_SESSION_DIR` overrides the
  default session directory beside the bridge. `TRACE_CONTROL_PORT=0` picks
  a free loopback port published in `session/status.json`.

## Campaigns

```bash
STS_RANDOM_MAX_RUNS=1 STS_RANDOM_OUTPUT_DIR=target/fresh-campaign \
  node simulator/tools/communication/run_random_fidelity_campaign.js
```

- Start with an idle, unowned session. Keep one command in flight. Never
  resend accepted commands, steal locks, auto-abandon or restart a failed
  campaign. Inspect cached state and preserve pending work after timeouts.
- The [collector](random_fidelity_collector.js) records PROFILE before START.
  Require `choice_index_schema: 1`. Sample uniformly from executable commands,
  including known failures. `selectable_choice_indices` indexes the original
  `choice_list` even when some potion offers are unavailable. Never renumber.
- Gameplay completions match command ID and advance execution and settlement
  counters by exactly one. STATE matches the poll ID without advancing either.
  PROFILE is transient. Cached observations cannot substitute for completion.
- Only `STS_RANDOM_MAX_RUNS=0` runs indefinitely. Set `STS_RANDOM_POLICY_SEED`,
  `STS_RANDOM_MAX_ACTIONS` and `STS_STARTING_HP` to positive integers when
  overriding defaults. Set `STS_RANDOM_ASCENSION` to `0`–`20` (default `0`).
  Record `STS_RANDOM_GAME_SEED_PREFIX` and `STS_RANDOM_SOURCE_VERSION` with the
  build.
- Resume only from a clean ledger with sealed `collected` / `game_over`
  entries and matching trace hashes and ascension level. Missing evidence,
  failures, ascension mismatches and interrupted owners require review and a
  fresh output directory.

## Timing

Build [SuperFastMode](https://github.com/Skrelpoid/SuperFastMode) with
`NO_INSTALL=1 ./simulator/mods/superfastmode-collection/install.sh` under WSL.
Deployment replaces the game's SuperFastMode.jar and requires a restart.
Keep the [upstream license](../../mods/superfastmode-collection/LICENSE).

- Accelerate visual fades. Use fixed 1/60 gameplay ticks for actions and for
  monster death/escape and player escape timers (`updateDeathAnimation` /
  `updateEscapeAnimation`) so `ExhaustAction` cannot expire while opening its
  selection and `endBattle() -> actionManager.clear()` cannot race post-lethal
  `Thorns`, `HealAction`, or `Burn` actions. Keep `AbstractDungeon.update` on
  raw time for playtime. Collection .1/.2 changed that clock and cannot
  validate time-gated events.
- Raw delta protects Gremlin Match clicks, `AbstractImageEvent`'s strict timer,
  `ShowCardAndObtainEffect` with Omamori, `ExhaustCardEffect` attribute resets
  and Smith/Toke grid ownership. See the [collection fork](../../mods/superfastmode-collection/).
- Empty queues alone cannot prove readiness. Wait for key/card acquisition,
  Souls, Recall/Dig, resumed Smith/Toke and Smoke Bomb transitions. Owned
  Codex, Retain and combat selection screens can accept input with pending
  work, while still waiting for active monsters to finish intent initialization
  (`Intent.DEBUG` -> public intent). Preserve queued actions and timers.
  `ExternalRngCapture` records typed call-time external inputs for process-global
  gameplay RNG: `CardGroup.getRandomCard(type, false)` (`MathUtils.random`) and
  `DiscardAtEndOfTurnAction.update()`'s unseeded `Collections.shuffle(c)` when
  two or more ethereal cards remain in hand.
  Require fresh diagnostics-off Dig coverage and same-command exhaust/retrieval
  evidence to qualify the build.
- For isolated observation set JVM property `communicationmod.diagnostics.path`
  to a fresh absolute file. `maxRecords`, `tailUpdates` and
  `minCommandExecutionSeq` under the same prefix bound the window. Observe
  truncation markers. Diagnostic writes can affect timing.

## Checks

```bash
node --test simulator/tools/communication/*.test.js simulator/tools/communication/trace_ui/server.test.js
node simulator/tools/communication/trace_tools.js validate path/to/trace.jsonl
node simulator/tools/communication/trace_tools.js report path/to/trace.jsonl
```
