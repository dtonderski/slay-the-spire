package communicationmod;

import com.badlogic.gdx.math.MathUtils;
import com.badlogic.gdx.math.RandomXS128;
import com.megacrit.cardcrawl.cards.AbstractCard;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;

/**
 * One-shot gameplay inputs captured from process-global RNG.
 *
 * Values are drained into the next CommunicationMod response. State words are
 * strings because the Node trace bridge cannot represent arbitrary Java longs
 * losslessly as JSON numbers.
 */
public final class ExternalRngCapture {
    private static final ArrayList<HashMap<String, Object>> pending = new ArrayList<>();

    private ExternalRngCapture() {}

    public static synchronized void recordCardGroupGetRandomCardByType(int rangeInclusive) {
        if (!(MathUtils.random instanceof RandomXS128)) {
            throw new IllegalStateException("MathUtils.random is not RandomXS128");
        }
        RandomXS128 rng = (RandomXS128) MathUtils.random;
        HashMap<String, Object> state = new HashMap<>();
        state.put("state0", formatStateWord(rng.getState(0)));
        state.put("state1", formatStateWord(rng.getState(1)));

        HashMap<String, Object> draw = new HashMap<>();
        draw.put("kind", "card_group_get_random_card_by_type");
        draw.put("state", state);
        draw.put("range_inclusive", rangeInclusive);
        pending.add(draw);
    }

    /**
     * Captures the call-time permutation produced by
     * {@code DiscardAtEndOfTurnAction.update()}'s unseeded
     * {@code Collections.shuffle(c)} on the non-retained hand when at least two
     * ethereal cards are present (so shuffle order can change ethereal exhaust
     * order). Each {@code order[k]} is the pre-shuffle index in {@code before}
     * of {@code after.get(k)}, matched by object identity.
     */
    public static synchronized void recordDiscardAtEndOfTurnShuffle(List<?> before, List<?> after) {
        if (before == null || after == null || before.size() != after.size()) {
            throw new IllegalStateException("DiscardAtEndOfTurnAction shuffle list size mismatch");
        }
        int etherealCount = 0;
        for (int i = 0; i < before.size(); i++) {
            Object item = before.get(i);
            if (item instanceof AbstractCard && ((AbstractCard) item).isEthereal) {
                etherealCount += 1;
            }
        }
        if (etherealCount < 2) {
            return;
        }
        boolean[] used = new boolean[before.size()];
        ArrayList<Integer> order = new ArrayList<>(after.size());
        for (int i = 0; i < after.size(); i++) {
            Object shuffledCard = after.get(i);
            int match = -1;
            for (int j = 0; j < before.size(); j++) {
                if (!used[j] && before.get(j) == shuffledCard) {
                    match = j;
                    break;
                }
            }
            if (match < 0) {
                throw new IllegalStateException(
                        "DiscardAtEndOfTurnAction shuffle output is not a permutation of input"
                );
            }
            used[match] = true;
            order.add(match);
        }
        HashMap<String, Object> draw = new HashMap<>();
        draw.put("kind", "discard_at_end_of_turn_shuffle");
        draw.put("order", order);
        pending.add(draw);
    }

    public static synchronized ArrayList<HashMap<String, Object>> drainPending() {
        ArrayList<HashMap<String, Object>> drained = new ArrayList<>(pending);
        pending.clear();
        return drained;
    }

    public static synchronized void clearPending() {
        pending.clear();
    }

    static String formatStateWord(long value) {
        return String.format("%016x", value);
    }
}
