# Parity Research Notes

Read this before changing RNG, action queues, save loading, or
map/reward/shop generation. Code and immutable traces are the regression record;
this file retains only source findings that are difficult to recover from code.

Target source refers to the PC `12-18-2022` desktop JAR unless stated otherwise.

## Authorities and prior art

- [CommunicationMod](https://github.com/ForgottenArbiter/CommunicationMod) is
  the primary real-game observation/control source. Its output is not complete
  hidden state.
- [sts_lightspeed](https://github.com/gamerpuppy/sts_lightspeed) is the closest
  simulator prior art for named RNG streams, save counters, Java/libGDX RNG,
  action queues, maps, rewards, shops, and content. It is a secondary oracle,
  never game authority.
- [spirecomm](https://github.com/ForgottenArbiter/spirecomm) is useful for
  CommunicationMod client/schema patterns.
- `rusted-spire`, `conquer-the-spire`, `bottled_ai`, `borg_the_spire`, and
  `gym-sts` are architectural comparisons, not parity authorities.
- RunHistoryPlus and run-history datasets support distribution checks, not
  transition parity.

The simulator keeps explicit action queues and named RNG streams. Immediate-
effect simplifications are unsuitable for exact replay.

## Seed and RNG

`SeedHelper.getLong` uppercases a seed, maps `O` to `0`, and parses base 35 with
`0123456789ABCDEFGHIJKLMNPQRSTUVWXYZ`. Captured checks:

- `VERIFY01` → `1957307888551`
- `CODEX03` → `22079335078`
- `CODEX04` → `22079335079`

Target `Random` wraps libGDX `RandomXS128`. Integer bounds are inclusive and
each public wrapper draw increments its counter. `Collections.shuffle` behavior
and whether it receives a Java `Random` seeded by `randomLong()` or the raw game
RNG are call-site-sensitive.

Relevant save counters include potion, relic, event, monster, merchant,
card-random, card, and treasure seed counts. Mid-run import requires an audited
mapping from each save field to a local stream; a base seed alone is
insufficient.

### Process-global RNG

Some gameplay calls use process-global `MathUtils.random`, whose position is not
derivable from the run seed. The audited vanilla case is The Courier's colored
replacement identity. Initial merchant stock and colorless replacement remain
seeded. Capture any non-seeded gameplay draw as a typed call-time external input;
never infer it from the observed result. See [`verification.md`](verification.md).

The audited path is `ShopScreen.purchaseCard` ->
`AbstractDungeon.getCardFromPool(rarity, purchased.type, false)` ->
`CardGroup.getRandomCard(type, false)`. It sorts the type-filtered rarity pool,
then calls `MathUtils.random(size - 1)`; `RandomXS128.nextLong(bound)` uses
rejection sampling, not a biased raw modulo. Rarity still uses `cardRng` and
`cardBlizzRandomizer` with ShopRoom's 9/37 thresholds; common Power falls back to
uncommon. Colorless replacements use seeded card selection instead.

An explicitly opted-in training profile may supply this typed environmental draw
from a separately seeded private `RandomXS128` provider. It must preserve the
candidate distribution and all named run streams, advance only at implemented
call sites, and retain state/counter across clones and snapshots. This is not a
model of cosmetic global draws or the real process's RNG position. Strict replay
never enables it or falls back to it. See [`python_api.md`](python_api.md#supported-surface-limits).

ExhumeAction's empty/singleton/full-hand shortcuts still exhaust their played
source through UseCardAction. Route that nonmodal source exhaust through the
normal typed CardExhausted callback event: Dead Branch reserves its random card
and queues generation before Dark Embrace draws. Inline power-only settlement
omitted that relic (FIDL00293 step352, plus four current first boundaries).
A copied use whose source is already exhausted must not retrigger the callback.

`Stack.applyPowers` computes discard size (+3 upgraded), then card block
modifiers; `use` queues that prepared amount. Later Ink Bottle reshuffles must
not change it. A card-queue copy applies powers anew before its own on-use hooks,
so it can count the original Stack in discard. Keep the prepared amount in its
serialized action, not an observed block or a pile-size estimate at gain time.
FIDL01243 step827 witnesses the previously unsupported zero-discard use.

`Distraction.use` reserves a typed random Skill immediately with cardRandomRng,
sets its cost to zero this turn, then queues MakeTempCardInHandAction; source
exhaust follows. A purge-on-use copy calls use afresh before its own on-use
callbacks, so it must reserve a new Skill after the original source's exhaust
callbacks, not reuse original content or roll at later insertion. QLFB00042
step1425 witnesses unsupported Distraction generating Havoc.

Conclude's DamageAllEnemiesAction precedes PressEndTurnButtonAction. The
latter has no DAMAGE type and is removed by clearPostCombatActions on lethal
all-enemy damage. Retain source UseCardAction settlement, not an invented
post-lethal end-turn hand/power window (QLFB00042 step1450 has Decay in hand).
This is point-in-time queued-action classification, not an HP/timing correction
or a perpetual veto on actions appended after that clear.

DiscoveryAction generates a fresh local three-card list before every duration
branch, even on retrieval/tail updates where that list is unused. Under the
already-supported collection.2 fixed60Hz action profile, ACTION_DUR_FAST=.25f
requires16 float-subtraction ticks: opening plus15 more generations. Typed and
colorless potion choices/skips must finish that same source-pool consumption as
the Discovery card, before queued draws/offers. Do not rebind the visible offer,
fit a draw count to later RNG outcomes, or claim this count for variable-FPS
vanilla. QLFD00047 Potion176/CHOOSE177 -> Wild Strike183 exposes the omission.

## Map and encounter generation

Target bytecode establishes:

- Act 1 map RNG starts from `seed + 1`.
- Maps have 15 rows, 7 columns, and 6 paths; topology is generated before room
  assignment and redundant destination edges are removed.
- Fixed rows are combat at 0, treasure at 8, and rest at 14 in normal runs.
- Act 1 discretionary chances are shop `.05`, rest `.12`, event `.22`, elite
  `.08`; room counts use `Math.round`.
- Room-list shuffle passes raw `RandomXS128` to `Collections.shuffle`, so raw
  state advances without incrementing the wrapper counter.
- Encounter lists use normalized weighted pools, first-strong exclusions, and
  no-repeat-last-two retries.
- Entering a room reinitializes monster HP, AI, shuffle, card-random, and misc
  streams from `seed + floor`.
- Combat deck shuffle uses Java `Collections.shuffle(new Random(shuffleRng.randomLong()))`.

Captured `VERIFY01` and `CODEX04` traces pin topology, room assignment, early
encounters, pile orientation, and floor-offset HP/AI behavior.

Colosseum's COWARDICE opens a dismissable map without ending its FIGHT dialog.
Keep the chained combat RNG owner through RETURN, then discard it at actual map
node entry. `Colosseum.reopen` after combat calls preBattlePrep/initializeDeck
(an unused shuffle); ordinary map RETURN does not call that hook again. FIDL00086
steps612/613/614 exercise COWARDICE/RETURN/VICTORY. Taskmaster's extra HP draw is
its constructor's54..60 super argument, not a generic draw between fights.

## Rewards, relics, and potions

`MoltenEgg2`, `ToxicEgg2` and `FrozenEgg2.onPreviewObtainCard` delegate to
`onObtainCard`: check the exact public Attack/Skill/Power type, canUpgrade and
not already upgraded. This does not require implemented play effects. Keep PC
library type metadata for all existing any-color reward keys independently of
those effects; an unmodeled Barrage is still an Attack, not a Frozen Egg target.
Preview, actual obtain and on-equip pending/queued rewards use the same gate.
Do not reject only because effect support is absent, or upgrade all unmodeled
cards merely because some egg is owned. Unknown nonlibrary identities still fail
closed, existing Searing Blow upgrade metadata remains authoritative, and these
metadata lookups consume no RNG. FIDL01364/1398 witnesses the missing Barrage
type after an already-modeled Fear No Evil lethal hit, not a Fear No Evil bug.

`MasterReality` costs1 (upgrade0) and queues `MasterRealityPower`, a nonstacking
presence marker (native amount-1; `AbstractPower.stackPower` ignores it). The
`ShowCardAndAddToHandEffect`, `ShowCardAndAddToDiscardEffect` and
`ShowCardAndAddToDrawPileEffect` constructors call upgrade on created cards
except Status/Curse. Apply this at creation/selected-copy insertion, including
full-hand discard, generated pile inserts, Anger/Dual Wield copies, start-turn
generation, Dead Branch and modal retrieval. Do not upgrade displayed offers,
ordinary moves, draws, virtual replay copies or Exhume's returned original.
This hook consumes no RNG and precedes the hand effect's Corruption cost write.
Unlike eggs, these constructors do not guard on already-upgraded; Searing Blow
copies therefore gain another upgrade while ordinary plus cards stay plus.
Master Reality's own upgradeBaseCost(0) preserves costForTurn's delta from the
live written cost, including combat-long and turn-only overrides. Its queued
BUFF application is cancelled by point-in-time lethal cleanup; later-created
work is not globally prohibited. FIDL01364/1602 is the native power witness.
This does not certify every existing upgrade adapter: other synthetic
cost-changing cards still use a generic upgrade-flag path which does not update
written cost overrides. A cost-written Creative AI copy is a source-backed
investigation lead. [Issue #201](https://github.com/dtonderski/slay-the-spire/issues/201)
tracks the audit. The interaction still needs a real-game witness.

`Perseverance` is a1-cost self-retaining Skill:5 block, upgrade+2 block and
magic2->3. `RestoreRetainedCardsAction` invokes onRetained on the actual
retain/selfRetain cards moved aside before the Pyramid/Equilibrium discard
check; Perseverance adds current magic to baseBlock. Store cumulative per-instance
combat growth, not retain-count times current upgrade, and never infer it from
an observed block. `makeStatEquivalentCopy` copies baseBlock; upgrade/copies keep
prior growth, fresh combat/deck cards start without it. Prepare each use/copy's
block before its own on-use callbacks, with normal Dex/Frail/NoBlock modifiers.
FIDL00213/1390 supplies the native Perseverance+7-block witness.

`EmptyDeckShuffleAction` calls relic `onShuffle` hooks in its constructor, even
when its later shuffle moves no cards. A DrawCardAction that overdraws a nonempty
but insufficient deck can construct this empty shuffle; a draw starting with both
piles empty returns without constructing one. Retain Sundial/Abacus callbacks,
not just the shuffle RNG draw. Their addToBot effects precede callbacks from the
existing draw segment (for example Void energy loss). FIDL00144 step1278 and seven
other complete regression captures witness this missing-callback family.

`MercuryHourglass.atTurnStart` queues DamageAllEnemiesAction before the opening
DrawCardAction. GameActionManager queues post-draw relic/power actions too;
Mercury's addToBot Stasis/Gremlin Horn callbacks wait behind those actions.
Apply the damage before drawing, but keep the death callbacks deferred. If it
newly kills the final enemy, point-in-time clearPostCombatActions cancels the
already-queued opening draw, generators, upgrades and buffs before any shuffle
constructor/RNG. An already-queued Brutality LoseHPAction is DAMAGE and survives;
its paired draw does not. Preserve Awakened One revival and later-created work,
not a global no-actions-after-victory rule. FIDL00674/300 exposes an extra shuffle
previously hidden until Sundial energy at313: fix queue ownership, never restore
an observed counter, burn RNG, or add/subtract a fitted energy/HP offset.

Normal potion rewards use `40 + potionChance`, roll `potionRng.random(99)`,
change the chance by ±10, then roll rarity and retry pool identities until the
rarity matches. Lab and Woman in Blue instead draw direct pool indices without
a rarity roll.

Courier potion replacement uses `StorePotion.purchasePotion` →
`AbstractDungeon.returnRandomPotion()`: roll potion rarity, then retry uniform
pool identities until rarity matches; only afterward price the replacement.
It does not use the single-draw `PotionHelper.getRandomPotion()` variant.
FIDL00591 step 1617 CHOOSE 11 witnesses Entropic Brew replaced by Flex Potion.
This seeded potion path is distinct from Courier's non-seeded colored cards.

Normal fights do not grant relics; elite rewards roll common/uncommon/rare with
target thresholds. Relic pools are Java-shuffled from `relicRng.randomLong()`
and ordinary offers pop from the front. Rejected spawn candidates are removed
and retries pop from the back. Only Exordium initializes the pools; later acts
retain depletion order.

Cursed Key selects its curse with `cardRng` and queues obtain publication rather
than mutating the deck synchronously. Event/reward obtain timing must follow the
target action/effect lifecycle rather than an observed deck snapshot.

## Source-backed interaction findings

- `ForeignInfluenceAction` generates only on its opening update, unlike
  Discovery's ignored tail generations. Each attempt rolls cardRandomRng99
  (55/30/15 common/uncommon/rare), then `CardLibrary.getAnyColorCard(ATTACK,
  rarity)`: exclude HEALING/locked cards, shuffle with one cardRandomRng long,
  sort by native cardID, select with **cardRng**, reject duplicate IDs.
  The unlocked pools contain43/48/15 attacks; Searing Blow's delegating
  constructor must not exclude it from uncommon metadata extraction.
  Combat receives this separate cardRng from simulator-owned run state on an
  accepted transition; snapshots preserve it and consumed counters return to
  the run owner. Missing standalone context fails closed. No observed offers
  or inferred offsets participate. A serialized UseCardAction boundary keeps
  source exhaust callbacks before later potion appends and copied card items.
  Retrieval uses normal cost unless upgraded; `setCostForTurn(0)` ignores X
  costs. Full hands receive the card in discard, and SKIP still settles source.
  FIDL01535/1139 opens Conclude/Claw/Skewer and completes1269 unchanged actions.

- `Doppelganger.use` queues `DoppelgangerAction` with captured energyOnUse.
  The wrapper computes X + Chemical X2 + upgrade1; only a positive effect
  addToBots Energized and DrawCardNextTurn applications and spends all live
  energy unless free. Energized caps its amount at999 and its recharge calls
  capped addEnergy; the draw power retains the full computed amount.
  Autoplay and copied uses are free, with their original X;
  original source exhaustion and ordinary power applications precede a copied
  CardQueueItem. Already-queued wrappers/applications are non-DAMAGE actions
  removed by point-in-time lethal cleanup, without restoring spent energy.
  `DrawCardNextTurnPower` (native ID `Draw Card`, priority20) draws after the
  opening draw and lower-priority post-draw powers, then queues its removal.
  This is not an increased base draw subject to Draw Reduction. Its on-draw
  addToBot callbacks follow Mayhem extraction and the base draw callbacks.
  FIDL01504/1176 is the immutable natural witness; synthetic controls cover
  copies, Havoc/Sundial, deferred Evolve, No Draw, and snapshots separately.
  Fair `energized` exposes the existing total next-turn-energy field (native
  green/blue Energized aggregate); `draw_card` exposes the visible draw buff.

- `Expertise.use` queues `ExpertiseAction(6/7)`, whose update reads the live
  hand size and addToTop's its deficit draw; No Draw suppresses the draw, not
  card legality or cost. The source in cardInUse does not occupy a hand slot.
  Pain's addToTop loss/Runic Cube draw precedes that read, while Ink Bottle's
  on-use draw follows it. FIDL01535 step747 witnesses the No Draw use; ordinary,
  upgraded, copied and callback-order controls are supplemental synthetic tests.

- Negative player Strength applications bound the actual permanent+temporary
  amount, just like positive applications. The permanent bookkeeping component
  may be below -999 while nominal loss is retained on a leftover end-turn frame;
  capping it alone invents Strength. Apply the incoming negative amount to the
  combined power, then represent that result without changing the pending debt.
  Artifact rejects before arithmetic, without repairing either component.
  Initialized leftover-end diagnostics cover Siphon and Spire Shield; these are
  source-backed robustness evidence, not natural prefix or real-game parity.

- `Flex.use` applies Strength then `LoseStrengthPower`. `StrengthPower.stackPower`
  clamps the visible total to ±999, but the loss inherits uncapped
  `AbstractPower.stackPower` and retains the nominal amount. Expiry can therefore
  leave Strength below its pre-Flex value when the gain was clipped. Artifact can
  block creation or later application of the loss. This boundary finding is
  source-backed, not established by a dedicated real-game boundary trace.
- The dungeon map overlays the current completed room. `ProceedButton.update`
  opens `DungeonMapScreen.open(false)` and sets `previousScreen=COMBAT_REWARD`
  when leaving reward UI. `CancelButton.update` delegates MAP cancellation to
  `AbstractDungeon.closeCurrentScreen`; `openPreviousScreen` reopens existing
  reward UI rather than regenerating rewards. `AbstractEvent.openMap` likewise
  opens a dismissable map, not a new room. Retain simulator-owned room screen
  payloads at that transition; RETURN changes screen ownership only. Actual map
  node entry discards the suspended owner. The earlier EventRoom branch in
  `ProceedButton.update` (offsets 282–385) is distinct: most event-owned rewards
  close back to the dialog, while the enumerated fight/Lab/Colosseum/Sphere/
  Mind Bloom exceptions open the map. Do not generalize the later non-event
  COMBAT_REWARD branch to all reward origins. FIDL00002 (step 61 RETURN) witnesses
  unclaimed gold; FIDL00233 (step 5 RETURN) witnesses unclaimed Neow potions.
  `Beggar.update` likewise opens the map after purge while retaining its final
  Leave dialog (FIDL00179, step 481 RETURN after grid CONFIRM).
  `Addict.buttonEffect` decline clears the initial offers and settles at
  screenNum 1 with only Leave. Returning from that map cannot reopen Offer Gold
  or Rob (FIDL00783, step 677 RETURN).
  `TombRedMask.buttonEffect` concludes an ignored initial offer at RESULT with
  only Leave, so RETURN cannot reopen mask purchase or the 222-gold option
  (FIDL00022, step 1403 RETURN).
  These witnesses do not certify every other event's completed-dialog stage or
  later divergences.

- `OrangePellets.onUseCard` queues `RemoveDebuffsAction.update`, which removes
  powers whose current type is `DEBUFF`. `StrengthPower.updateDescription`
  classifies the actual current amount, not a permanent/temporary bookkeeping
  component. Removing `LoseStrengthPower` does not execute its expiry: positive
  current Strength stays unchanged, while negative current Strength is removed.
  This classification finding is source-backed, not established by a dedicated
  real-game boundary trace.
- `RedSkull.onNotBloodied` applies negative `StrengthPower` through
  `ApplyPowerAction`, so Artifact can block its removal. The relic's active flag
  still resets; a subsequent heal does not retry the blocked loss. This is
  source-backed, not established by a dedicated real-game interaction trace.
- `GainStrengthPower` has ID `Shackled` and type `DEBUFF`, but
  `SadisticPower.onApplyPower` explicitly excludes that ID before its damage
  callback. Dark Shackles therefore triggers Sadistic Nature only for incoming
  negative Strength, not for its recovery power, including existing/capped
  stacks. Do not infer callbacks from the DEBUFF type alone: a rejected
  double-callback experiment diverged in six unchanged reviewed traces. The
  existing single-callback behavior passes those traces and source-backed
  synthetic controls; no gameplay fix was needed for this finding.
- `FocusPower` differs from Strength/Dexterity: its constructor retains the
  raw initial amount; `stackPower` caps an **existing** Focus amount to +/-999.
  `stackPower`/`reducePower` queue removal at zero, so the settled model's zero
  Focus denotes absence for subsequent monster applications. Do not globally
  cap initial raw Focus or preclip incoming stack input. Shield's Focus branch
  must retain its real AI boolean draw and empty-orb-slot condition; initialize
  its rolled intents through combat entry rather than treating a pending-roll
  monster constructor as an accepted combat state.

- Lagavulin's `takeTurn` queues negative Dexterity **before** negative
  Strength. A single Artifact therefore blocks Dexterity, not Strength.
  Its constructor chooses -2 at A18+, otherwise -1. A near-limit clipped
  final stat can mask a missing potency increase; inspect the actual action
  order/amount separately. The initial Strength-first cap-test expectation
  was invalidated, not accepted as gameplay evidence. These ordering/potency
  findings remain distinct from the actual Dexterity reduction cap fix.

- `StrengthPower` caps its constructor amount, but `ApplyPowerAction.update`
  calls an existing matching power's `stackPower` with the action's raw
  `amount`, not the newly constructed power's capped amount. Do not preclip
  that stacking input: existing -999 Strength plus a raw1000 application
  becomes1, not0. Bound the resulting actual power through `stackPower`.
  This distinction is source-backed synthetic coverage, not a dedicated
  real-game extreme-amount interaction trace.

- A legacy hand-discard publication must retain the typed addToBot exhaust
  callbacks, not execute Feel No Pain and restore block or derive its amount
  from a clipped block delta. `CardGroup.moveToExhaustPile` invokes relics
  before powers; Dead Branch creates its card at that callback, while its
  insertion, Feel No Pain's nominal GainBlockAction, and Dark Embrace's draw
  remain queued. Keep generated cards authoritative during the hold and
  preserve each positive gain's later Juggernaut callback, including capped
  gains. Nonzero old debug block aggregates lack that per-exhaust context;
  reject rather than infer it from current amounts or observations. This is
  initialized lifecycle/ownership coverage, not proof that the exposed legacy
  helper is reached by vanilla or dedicated publication-trace parity. The
  existing FNP-before-DE mapping and normal END pipeline remain separate from
  a universal power-list insertion-order audit.

- `LoseDexterityPower.atEndOfTurn` queues an incoming negative
  `DexterityPower`, then removal of `DexLoss` even when Artifact blocks the
  loss. Resolve this in the end-turn power window, before monster debuffs,
  rather than subtracting at next player start. Actual simulator Dexterity
  already includes temporary gains; `temp_dexterity` is nominal loss debt, not
  another component of the amount as with temporary Strength. Negative
  application caps at -999; rejecting it with Artifact must not clamp or
  otherwise repair an unchanged amount. These boundaries are source-backed
  synthetic coverage, not dedicated interaction-trace parity; broader mixed
  power ordering and potion queues remain separate audits.
- `ThornsPower.onAttacked` queues THORNS `DamageAction` with `addToTop`:
  all-enemy damage completes its indexed loop before reflections execute in
  reverse insertion order. `VampireDamageAllEnemiesAction` queues Reaper's heal
  with `addToBot`, behind those reflections. Fairy/Lizard Tail revival happens
  within `AbstractPlayer.damage`; genuine death freezes subsequent action
  dispatch. Publish consumed revival resources to their run owner before any
  fallback checks them. The reviewed corpus covers Reaper regression; extreme
  reflected damage/revival combinations remain source-backed synthetic tests,
  not dedicated real-game interaction parity.
- Summoned Gremlins consume an identity draw and an otherwise ignored opening
  AI roll before their fixed opening move.
- `TimeWarpPower.onAfterUseCard` calls the early-end sequence and queues
  positive `StrengthPower` with `addToBot` after the card's use effects. Capped
  Strength gains are noncommutative with Disarm: reduce first, then apply the
  gain; do not clamp an eager gain before resolving the queued reduction.
  Same-frame duplicate Time Eater queues can already hold pre-gain
  `DamageInfo`; lagged-confirm queues instead use live Strength. Preserve the
  actual pre-gain power context in serialized internal queue state, not by
  subtracting nominal2 from a clipped total, or by temporarily changing
  accepted Strength and restoring selected fields after damage preparation.
  Missing pending damage context is invalid state, not permission to infer it
  from an observation. Synthetic boundary tests supplement unchanged reviewed
  traces; they do not establish dedicated boundary-interaction trace parity.
- Writhing Mass attack-triggered rerolls are queued, consume AI RNG, and update
  move history; Mega Debuff adds Parasite but no ordinary debuffs.
- Secret Portal eligibility depends on target gameplay time, not wall-clock
  trace timestamps. Target playtime is an explicit input, not action-completion
  evidence.
- Neow obtain ordering can depend on whether an update occurs before the choice;
  any timing input must come from pre-state/action metadata, never post-state.
- Mushrooms `Stomp` followed by target-only `Fight` confirmation is one semantic
  simulator event choice; the encounter has three Fungi Beasts.
- Random card upgrades seed Java shuffle from `miscRng.randomLong()`; Neow paths
  consume a hidden misc draw before relic equip.
- `Blur.use` queues card-modified block5 (8 upgraded), then BlurPower1.
  Prepare block before on-use callbacks; each copied use re-prepares from its
  live modifiers instead of replaying the original's prepared amount.
  `GameActionManager.getNextAction` calls MonsterGroup's player atEndOfRound
  callbacks, which only queue Blur's reduction, then synchronously checks
  hasPower(Barricade)/hasPower(Blur) before normal block loss or Calipers15.
  Therefore retention reads active Blur before its queued expiry settles; do
  not decrement it first and repair lost block afterward. Repeated applications
  stack duration, not block permanence; expiry still runs under Barricade.
  QLFH00025 step1936 and the remaining prefix through terminal action2121 replay
  with this rule. Public Blur is exported as a power; Python card/power numeric
  vocabulary entries are appended without renumbering existing v1 IDs.
- `Tempest.use` queues `TempestAction` with captured energyOnUse, upgrade and
  freeToPlayOnce. At resolution it adds Chemical X2 and upgrade1, appends that
  many Lightning ChannelActions with addToBot, and only for a positive effect
  spends the entire live EnergyPanel total unless free. Consequently source
  UseCardAction/exhaust reservation precedes channels; copies retain X but are
  autoplay-free and must not reexhaust the original. Do not replace live energy
  with captured X. ChannelAction has no DAMAGE type and TempestAction is SPECIAL:
  existing queued instances are removed by clearPostCombatActions, whereas
  later-created ones remain eligible. Lightning.onEvoke queues its evoke action
  addToTop before the next channel. QLFH00025 step1802 witnesses Tempest+ at X3
  with one slot (four channels, three8-damage evokes), advancing to a separate
  later unsupported card. This prefix does not certify every orb/callback or
  HP-loss-draw combination; broader Pain queue work remains independent.
- `PlayTopCardAction.update` queues its empty-deck shuffle and retry with
  `addToTop`; `EmptyDeckShuffleAction` constructor relic callbacks instead
  append with `addToBot`. Its `NewQueueCardAction.update` captures current energy
  in `CardQueueItem.energyOnUse` before those ordinary callbacks drain, while
  the card itself is serviced afterward. Preserve that captured value in the
  parked item, separately from live player energy; do not execute Sundial eagerly
  or change energy temporarily to prepare X effects. Whirlwind, Skewer, Malaise
  and Transmutation use this context, as does Necronomicon's X-cost eligibility.
  A queued X play missing the context fails closed; it is not inferred from an
  observed energy or the later live amount. Keep Abacus's queued block distinct
  from promoted on-use Rage block. FIDL01405 step585 witnesses Havoc selecting
  Whirlwind at2 energy before Sundial gains2; the corrected prefix advances to a
  separate later boundary. These findings do not claim every X card's own action
  lifecycle has been audited.
- Distilled Chaos constructs three PlayTop actions up front. Selected cards stay
  in limbo and are excluded from an intervening empty-deck shuffle. Use the same
  action/card lanes for immediate and screen-delayed use: every ordinary action
  drains before parked card items. A Scry pause must not stage a sibling into
  hand under a later Elixir/Gambler selector or restore held siblings into draw.
  Later potion addToBot actions follow older ordinary actions but precede parked
  card items. This source-backed reduction of random failure948657 is not
  dedicated interaction-trace parity. Combat potions
  that `addToBot(DrawCardAction)` (Swift Potion) likewise wait behind an open
  `AttackFromDeckToHandAction` / `SkillFromDeckToHandAction` grid; the draw pile
  on screen is still the live deck. `DiscoveryAction` (potion rewards) and
  `ChooseOneColorless` (Toolbox) likewise remain the action manager's current
  action until retrieval completes. Swift's draw and Snecko Oil's draw followed
  by `RandomizeHandCostAction` append behind that action, not into the open
  screen's hand. Toolbox's already-queued opening draw precedes potions drunk
  during the offer. A later queued potion reward is another FIFO barrier: draws
  appended before it settle before it, while draws appended after it wait for
  its selection. These are source-backed ordering rules, not dedicated
  real-game interaction trace parity. `CodexAction` likewise remains current
  until its offer closes: Swift/Snecko actions follow the already-queued
  end-turn power/orb callbacks and precede `DiscardAtEndOfTurnAction` and the
  monster turn. `NoDrawPower.atEndOfTurn` queues removal before those later
  potion draws, even when Combust's own callbacks ran while No Draw was active.
  Another queued potion reward pauses this continuation before discard. Keep
  pending potion actions outside the Codex decision so the existing explicit
  multi-stage publication hooks do not discard them; preservation by those
  hooks is infrastructure coverage, not dedicated interaction-trace parity.
  `Elixir.use` queues `ExhaustAction`; `GamblersBrew.use` queues
  `GamblingChipAction` only when the hand is nonempty at use time. Keep these
  as pending actions, not prebuilt decisions: their selectors read the live
  hand at action start and must not replace the current offer/grid. In combat,
  `ToyOrnithopter.onUsePotion` queues `HealAction` after the potion's selector;
  that heal therefore waits for confirmation too. These selection boundaries
  remain source-backed synthetic coverage, not dedicated interaction traces.
  Swift/Snecko must use the same action queue even without a screen. Draw-time
  Confusion advances the live `cardRandomRng` before hand randomization; never
  randomize from a run RNG cloned before the draw. Fire Breathing's on-draw
  damage is `addToBot`, behind Snecko's already-queued randomizer and the
  potion-use heal; a subsequent Gremlin Horn draw is not retroactively given
  Snecko Oil costs. Toy Ornithopter's heal also stays behind an open reward/grid
  for these draw potions. These are source-backed, not dedicated trace parity.
  Queue later potion offers as typed actions too: `DiscoveryAction.update`
  generates choices at action start, not at potion use. `returnTrulyRandomCardInCombat`
  uses `cardRandomRng`, so an earlier Snecko randomizer changes a later offer.
  A draw's `FireBreathingPower.onCardDraw` damage appends behind that later
  offer and must wait for its retrieval. Keep reward-potion Toy Ornithopter
  heals in the same FIFO lane rather than applying them outside the queue.
  If the earlier Nilry end-turn power queue kills the final enemy, retain pending
  potion HealActions and drain them before victory/Burning Blood settlement;
  `clearPostCombatActions` removes draws, not heals.
  The synthetic FIFO tests cover these boundaries, not dedicated trace parity.
  `DamageAction` and `DamageAllEnemiesAction` call `clearPostCombatActions`
  at the final lethal boundary. It removes already-queued `DrawCardAction`,
  `RandomizeHandCostAction`, `GainEnergyAction`, and queued potion offers/hand
  selectors, while preserving HealAction, GainBlockAction, UseCardAction and
  DAMAGE-type actions. Dropping a queued selector must not strand its later
  potion-use heal behind an unanswerable post-victory screen. This is a point-in-time
  filter, not a perpetual dead-room veto: `getNextAction` still services a
  nonempty queue without testing for living enemies. A later completed THORNS
  DamageAction or DamageAllEnemiesAction invokes another clear when the room
  is still dead, cancelling actions appended since the previous clear. Awakened One's first-form
  half-death is not a final kill. Keep later-created actions distinct from those
  queued at the clear boundary. These are source-backed, not dedicated trace
  parity; mappings of other action classes and other potion callback timing
  remain separate audits.
- `ExhaustAction.update` (True Grit+) and `DualWieldAction.update` decide their
  zero/singleton shortcuts from the live eligible hand when the action resolves,
  not when `card.use()` creates the queue. Dual Wield is still playable with no
  eligible target. `ApotheosisAction.update` upgrades hand, draw, discard, and
  exhaust piles. These rules are source-backed with synthetic regression
  coverage; unchanged corpus replay is not dedicated interaction-trace parity.
- Boss identity first follows unseen-profile progression; traces requiring it
  carry explicit `boss_unlocks` input.
- Grid preview cancellation is not whole-grid cancellation: target
  `CancelButton.update` dispatches to `GridCardSelectScreen.cancelUpgrade` while
  an upgrade/transform/purge confirmation preview is open. It clears that
  preview but keeps the grid and its owner, even when the underlying selection
  is mandatory. QLFR00001's Neow purge select/CANCEL/reselect/CONFIRM sequence
  pins this distinction; cancellation itself does not commit the card effect.
- Dead Adventurer searches consume encounter RNG immediately; safe rewards and
  failed-fight exposure occur in that transition.
- The Library adds rolled cards to the bottom at index zero, reversing visible
  grid order relative to RNG roll order.
- Act 4 key acquisition, burning-elite buff selection, Shield/Spear cycles, and
  Heart powers/order are pinned from target bytecode and real traces.
- Duplication Potion / Double Tap / Echo Form `onUseCard` (`DuplicationPower`,
  `DoubleTapPower`, `EchoPower`) `makeSameInstanceOf()` a `purgeOnUse` copy into
  limbo and `addCardQueueItem(..., true)`. `GameActionManager.getNextAction`
  services that card-queue item only after the action queue drains, so the
  original's `use()` actions and `UseCardAction` settlement run first. The copy
  is autoplay/`ignoreEnergyOnUse`; X-cost autoplay sets `freeToPlayOnce`. Copied
  `DrawCardAction` / `MakeTempCardInHandAction` / `PutOnDeckAction` therefore
  must not require or relocate the original physical card. Forethought uses
  `ForethoughtAction`, not `PutOnDeckAction`: empty hand is a no-op; unupgraded
  singleton auto-places `getTopCard()` and sets `freeToPlayOnce` when `cost > 0`;
  upgraded opens an any-number/`canPickZero` screen. A copied Forethought must
  re-read the live hand instead of replaying the original auto-place card id.

`SpeedPotion.use` addToBots positive Dexterity's ApplyPowerAction, then
DexLoss's ApplyPowerAction; its use-heal follows both. They wait behind the
current offer/selector and read live amounts at execution. During Codex, the
already-queued end powers run before these incoming potion powers: new DexLoss
therefore survives until the next end-power window, not the intervening player
start. Retain nominal debt and Artifact rejection before rejected-debt arithmetic.
This is source-backed synthetic coverage, not dedicated interaction trace parity;
AncientPotion's incoming Artifact likewise waits behind the current action and
cannot reject a preceding queued Speed loss or end-power loss before it is
actually applied. Reverse Ancient/Speed order is intentionally noncommutative.
StrengthPotion likewise queues its positive Strength application before the use
heal. SteroidPotion (Flex Potion) queues positive Strength, then creation of
LoseStrengthPower, then the heal. That loss application changes nominal debt,
not actual Strength; in the split representation it shifts bookkeeping components
without undoing the preceding capped positive application. Reject new debt with
Artifact before rejected-debt arithmetic. Old Flex loss must settle in Codex's
old END window, while a new loss applied after that window survives the intervening
player start until the next END. Keep this phase distinction in private lifecycle
state, not by clearing at start and repairing an observed amount afterward.
These are source-backed synthetic prefixes, not dedicated interaction-trace parity.
Other stat/power potions' own action queues remain separate audits.

`NoBlockPower` inherits `AbstractPower.stackPower`: repeated Panic Buttons add
duration, rather than refreshing with max(existing, 2). Artifact rejects an
incoming stack before duration arithmetic. FIDL00848 steps910/913 show2->4; after
three END boundaries the remaining1 still prevents Iron Wave at step922.

## Collection timing lesson

A historical SuperFastMode fork multiplied gameplay delta and caused frame-rate-
dependent skipped card retrieval. A later fork fixed action ticks but still
corrupted the dungeon playtime clock. Those cohorts remain non-authoritative.
Collection acceleration must separate visual timing from gameplay action ticks
and the raw dungeon clock.

`ExhaustAllNonAttackAction` snapshots hand in forward order but addToTop's each
`ExhaustSpecificCardAction`, so Sever Soul's physical exhausts resolve in reverse
hand order. This order survives into later Exhume indices: FIDL00022 step1580
exhausts Defend/Fire Breathing/Dazed/Offering, then index3 at1586 returns Offering.
Do not reverse the exhaust pile or bind to observed UUIDs to repair a bad batch.

## Research discipline

For new parity-sensitive behavior, record the target class/method or immutable
trace in the change and test. Prefer decompiled target source plus trace evidence.
Do not create a standalone design note for each fix; Git history, tests, and the
trace corpus hold routine evidence. Update this file only for a durable finding
that future implementation cannot readily recover.
