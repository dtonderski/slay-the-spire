package skrelpoid.superfastmode.patches;

import com.evacipated.cardcrawl.modthespire.lib.SpirePatch;
import javassist.CannotCompileException;
import javassist.expr.ExprEditor;
import javassist.expr.MethodCall;

/**
 * Covers target action implementations and combat end-of-battle lifecycle
 * timers that subtract getDeltaTime directly instead of delegating to
 * AbstractGameAction.tickDuration.
 *
 * The action list comes from a target-jar constant-pool audit of every class
 * below com.megacrit.cardcrawl.actions. AbstractMonster.updateDeathAnimation,
 * AbstractMonster.updateEscapeAnimation, and AbstractPlayer.updateEscapeAnimation
 * invoke AbstractRoom.endBattle() -> actionManager.clear() on expiry, so they
 * must advance on the same canonical 60 Hz gameplay clock as AbstractGameAction
 * rather than multiplied delta (which raced post-lethal Thorns/Bite/Burn actions
 * in FIDL00705, FIDL00850, and QLFK00079).
 */
public class GameplayDeltaPatches {

    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.ApplyPoisonOnRandomMonsterAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.ApplyPowerAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.DrawCardAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.FastDrawCardAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.MakeTempCardAtBottomOfDeckAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.MakeTempCardInDiscardAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.common.MakeTempCardInDrawPileAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.defect.ScrapeAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.actions.unique.RipAndTearAction.class, method = "update")
    @SpirePatch(clz = com.megacrit.cardcrawl.monsters.AbstractMonster.class, method = "updateDeathAnimation")
    @SpirePatch(clz = com.megacrit.cardcrawl.monsters.AbstractMonster.class, method = "updateEscapeAnimation")
    @SpirePatch(clz = com.megacrit.cardcrawl.characters.AbstractPlayer.class, method = "updateEscapeAnimation")
    public static class DeterministicDirectGameplayDelta {
        public static ExprEditor Instrument() {
            return new ExprEditor() {
                @Override
                public void edit(MethodCall method) throws CannotCompileException {
                    if (method.getMethodName().equals("getDeltaTime")) {
                        method.replace("{ $_ = skrelpoid.superfastmode.SuperFastMode.getGameplayDelta(); }");
                    }
                }
            };
        }
    }
}
