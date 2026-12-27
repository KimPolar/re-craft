import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.lang.classfile.ClassFile;
import java.lang.classfile.ClassTransform;
import java.lang.classfile.CodeBuilder;
import java.lang.classfile.CodeElement;
import java.lang.classfile.CodeTransform;
import java.lang.classfile.Instruction;
import java.lang.classfile.Label;
import java.lang.classfile.Opcode;
import java.lang.classfile.instruction.BranchInstruction;
import java.lang.classfile.instruction.FieldInstruction;
import java.lang.classfile.instruction.LabelTarget;
import java.security.ProtectionDomain;

/** Isolate the original doTick statistics bytecode without loading game classes before premain. */
public final class PlayerTimeStatisticsAgent {
    static volatile boolean transformed;

    static final class IsolateStatistics implements CodeTransform {
        Label enter;
        Label skip;
        boolean skipping;
        boolean found;
        boolean ended;

        @Override public void accept(CodeBuilder builder, CodeElement element) {
            if (ended) return;
            if (element instanceof BranchInstruction branch && enter == null
                    && branch.opcode() == Opcode.IFEQ) enter = branch.target();
            else if (element instanceof BranchInstruction branch && enter != null
                    && skip == null && branch.opcode() == Opcode.IFNE) skip = branch.target();
            if (element instanceof LabelTarget target && target.label().equals(enter)) {
                builder.with(element);
                skipping = true;
                return;
            }
            if (skipping) {
                if (element instanceof FieldInstruction field && field.opcode() == Opcode.GETSTATIC
                        && field.owner().name().equalsString("net/minecraft/stats/Stats")
                        && field.name().equalsString("PLAY_TIME")) {
                    builder.aload(0);
                    builder.with(element);
                    skipping = false;
                    found = true;
                }
                return;
            }
            if (element instanceof LabelTarget target && target.label().equals(skip)) {
                builder.with(element);
                builder.return_();
                ended = true;
                return;
            }
            // ClassFile rebuilds stack maps for the retained body.
            if (element instanceof Instruction || element instanceof LabelTarget) builder.with(element);
        }

        @Override public void atEnd(CodeBuilder builder) {
            if (enter == null || skip == null || !found || !ended)
                throw new IllegalStateException("unexpected 26.3 doTick bytecode");
        }
    }

    public static void premain(String ignored, Instrumentation instrumentation) {
        instrumentation.addTransformer(new ClassFileTransformer() {
            @Override public byte[] transform(Module module, ClassLoader loader, String name,
                    Class<?> type, ProtectionDomain domain, byte[] bytes) {
                if (!"net/minecraft/server/level/ServerPlayer".equals(name)) return null;
                try {
                    var classFile = ClassFile.of();
                    var model = classFile.parse(bytes);
                    var isolated = classFile.transformClass(model,
                        ClassTransform.transformingMethodBodies(
                            method -> method.methodName().equalsString("doTick")
                                && method.methodType().equalsString("()V"),
                            new IsolateStatistics()));
                    transformed = true;
                    return isolated;
                } catch (Throwable failure) {
                    failure.printStackTrace();
                    throw new IllegalStateException("could not isolate Java's doTick statistic block", failure);
                }
            }
        });
    }
}
