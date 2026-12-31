package communicationmod;

import com.badlogic.gdx.math.MathUtils;
import com.badlogic.gdx.math.RandomXS128;
import com.megacrit.cardcrawl.cards.AbstractCard;
import com.megacrit.cardcrawl.characters.AbstractPlayer;
import com.megacrit.cardcrawl.monsters.AbstractMonster;
import com.megacrit.cardcrawl.rooms.AbstractRoom;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import sun.misc.Unsafe;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

public class ExternalRngCaptureTest {
    private TestStateSnapshot statics;

    @Before
    public void captureStatics() {
        statics = TestStateSnapshot.of(GameStateListener.class);
    }

    @After
    public void restoreStatics() {
        statics.restore();
    }

    public static void main(String[] args) throws Exception {
        ExternalRngCaptureTest test = new ExternalRngCaptureTest();
        test.capturesExternalRngAndChecksBoundaryHelpers();
        test.capturesDiscardAtEndOfTurnShuffleOnlyWhenMultipleEtherealsPresent();
    }

    @Test
    public void capturesExternalRngAndChecksBoundaryHelpers() {
        RandomXS128 original = (RandomXS128) MathUtils.random;
        try {
            RandomXS128 rng = new RandomXS128(
                    0x0123456789ABCDEFL,
                    0xFEDCBA9876543210L
            );
            MathUtils.random = rng;
            ExternalRngCapture.clearPending();
            ExternalRngCapture.recordCardGroupGetRandomCardByType(16);

            assertEquals(0x0123456789ABCDEFL, rng.getState(0));
            assertEquals(0xFEDCBA9876543210L, rng.getState(1));
            ArrayList<HashMap<String, Object>> draws = ExternalRngCapture.drainPending();
            assertEquals(1, draws.size());
            HashMap<String, Object> draw = draws.get(0);
            assertEquals("card_group_get_random_card_by_type", draw.get("kind"));
            assertEquals(16, draw.get("range_inclusive"));
            @SuppressWarnings("unchecked")
            HashMap<String, Object> state = (HashMap<String, Object>) draw.get("state");
            assertEquals("0123456789abcdef", state.get("state0"));
            assertEquals("fedcba9876543210", state.get("state1"));
            assertTrue(ExternalRngCapture.drainPending().isEmpty());

            GameStateListener.resetStateVariables();
            assertEquals(7, GameStateListener.getBoundarySchema());
            assertFalse(GameStateListener.hasCompletingBoundary());
            long executionSeq = GameStateListener.getCommandExecutionSeq();
            GameStateListener.registerCommandExecution();
            assertEquals(executionSeq + 1L, GameStateListener.getCommandExecutionSeq());
            GameStateListener.resetStateVariables();
            assertEquals(executionSeq + 1L, GameStateListener.getCommandExecutionSeq());
            assertFalse(GameStateListener.hasCompletingBoundary());
            GameStateListener.registerStatePoll();
            assertTrue(GameStateListener.hasCompletingBoundary());
            assertEquals("poll", GameStateListener.consumeBoundaryKind());
            assertFalse(GameStateListener.hasCompletingBoundary());

            assertTrue(GameStateListener.isEndTurnUnresolved(
                    true,
                    true,
                    AbstractRoom.RoomPhase.COMBAT,
                    true
            ));
            assertFalse(GameStateListener.isEndTurnUnresolved(
                    true,
                    true,
                    AbstractRoom.RoomPhase.COMPLETE,
                    true
            ));
            assertFalse(GameStateListener.isEndTurnUnresolved(
                    true,
                    true,
                    AbstractRoom.RoomPhase.COMBAT,
                    false
            ));

            assertTrue(GameStateListener.retainDeferredOutOfCombatUpdate(true, false));
            assertFalse(GameStateListener.retainDeferredOutOfCombatUpdate(true, true));
            assertFalse(GameStateListener.retainDeferredOutOfCombatUpdate(false, false));

            // AbstractEvent.update() only enters its countdown branch when
            // positive; zero and an already-expired negative value are ready.
            assertTrue(GameStateListener.eventWaitTimerPending(0.1F));
            assertFalse(GameStateListener.eventWaitTimerPending(0.0F));
            assertFalse(GameStateListener.eventWaitTimerPending(-0.1F));

            // Smoke Bomb leaves the player in the target escape animation
            // until AbstractRoom.endBattle opens the smoked reward.
            assertTrue(GameStateListener.playerEscapeAnimationPending(true, true));
            assertFalse(GameStateListener.playerEscapeAnimationPending(true, false));
            assertFalse(GameStateListener.playerEscapeAnimationPending(false, true));

            assertTrue(GameStateListener.isQuiescentCombatBoundaryReady(false, true, true));
            assertFalse(GameStateListener.isQuiescentCombatBoundaryReady(true, true, true));
            assertFalse(GameStateListener.isQuiescentCombatBoundaryReady(false, false, true));
            assertFalse(GameStateListener.isQuiescentCombatBoundaryReady(false, true, false));

            // Turn-1 combat modals (e.g. Gambling Chip HAND_SELECT) must also
            // wait for BattleStartEffect to initialize active monster intents.
            assertTrue(GameStateListener.isCombatModalBoundaryReady(true, true));
            assertFalse(GameStateListener.isCombatModalBoundaryReady(true, false));
            assertFalse(GameStateListener.isCombatModalBoundaryReady(false, true));
            assertFalse(GameStateListener.isCombatModalBoundaryReady(false, false));
        } finally {
            MathUtils.random = original;
            ExternalRngCapture.clearPending();
        }
    }

    @Test
    public void capturesDiscardAtEndOfTurnShuffleOnlyWhenMultipleEtherealsPresent() throws Exception {
        ExternalRngCapture.clearPending();
        try {
            AbstractCard strike = testCard("Strike_R", false);
            AbstractCard dazedA = testCard("Dazed", true);
            AbstractCard dazedB = testCard("Dazed", true);

            // 0 or 1 ethereal card cannot produce shuffle-dependent exhaust order.
            ExternalRngCapture.recordDiscardAtEndOfTurnShuffle(
                    Arrays.asList(strike),
                    Arrays.asList(strike)
            );
            ExternalRngCapture.recordDiscardAtEndOfTurnShuffle(
                    Arrays.asList(strike, dazedA),
                    Arrays.asList(dazedA, strike)
            );
            assertTrue(ExternalRngCapture.drainPending().isEmpty());

            // 2+ ethereal cards (including identical cardIDs) record exact
            // pre-shuffle indices matched by object identity.
            ExternalRngCapture.recordDiscardAtEndOfTurnShuffle(
                    Arrays.asList(dazedA, strike, dazedB),
                    Arrays.asList(dazedB, dazedA, strike)
            );
            ArrayList<HashMap<String, Object>> draws = ExternalRngCapture.drainPending();
            assertEquals(1, draws.size());
            HashMap<String, Object> draw = draws.get(0);
            assertEquals("discard_at_end_of_turn_shuffle", draw.get("kind"));
            assertEquals(Arrays.asList(2, 0, 1), draw.get("order"));
            assertTrue(ExternalRngCapture.drainPending().isEmpty());

            // Non-permutation output fails closed without polluting pending.
            try {
                ExternalRngCapture.recordDiscardAtEndOfTurnShuffle(
                        Arrays.asList(dazedA, dazedB),
                        Arrays.asList(dazedA, dazedA)
                );
                fail("expected IllegalStateException for non-permutation shuffle output");
            } catch (IllegalStateException expected) {
                assertTrue(ExternalRngCapture.drainPending().isEmpty());
            }
        } finally {
            ExternalRngCapture.clearPending();
        }
    }

    private static AbstractCard testCard(String id, boolean isEthereal) throws Exception {
        TestCard card = (TestCard) unsafe().allocateInstance(TestCard.class);
        card.cardID = id;
        card.isEthereal = isEthereal;
        return card;
    }

    private static Unsafe unsafe() throws Exception {
        Field field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        return (Unsafe) field.get(null);
    }

    private static final class TestCard extends AbstractCard {
        TestCard() {
            super("test", "test", "test", 0, "", CardType.SKILL, CardColor.COLORLESS, CardRarity.SPECIAL, CardTarget.NONE);
        }

        @Override
        public void use(AbstractPlayer p, AbstractMonster m) {}

        @Override
        public void upgrade() {}

        @Override
        public AbstractCard makeCopy() {
            return this;
        }
    }
}
