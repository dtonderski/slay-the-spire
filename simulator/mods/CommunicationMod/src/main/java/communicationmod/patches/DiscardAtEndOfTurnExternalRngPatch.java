package communicationmod.patches;

import com.evacipated.cardcrawl.modthespire.lib.SpirePatch;
import com.megacrit.cardcrawl.actions.common.DiscardAtEndOfTurnAction;
import javassist.CannotCompileException;
import javassist.expr.ExprEditor;
import javassist.expr.MethodCall;

public class DiscardAtEndOfTurnExternalRngPatch {
    @SpirePatch(
            clz = DiscardAtEndOfTurnAction.class,
            method = "update"
    )
    public static class UpdateShufflePatch {
        public static ExprEditor Instrument() {
            return new ExprEditor() {
                @Override
                public void edit(MethodCall m) throws CannotCompileException {
                    if (m.getClassName().equals("java.util.Collections")
                            && m.getMethodName().equals("shuffle")
                            && (m.getSignature().equals("(Ljava/util/List;)V")
                                    || m.getSignature().equals("(Ljava/util/List;Ljava/util/Random;)V"))) {
                        m.replace(
                                "{ java.util.ArrayList __cmBefore = new java.util.ArrayList($1); "
                                + "$proceed($$); "
                                + "communicationmod.ExternalRngCapture.recordDiscardAtEndOfTurnShuffle(__cmBefore, $1); }"
                        );
                    }
                }
            };
        }
    }
}
