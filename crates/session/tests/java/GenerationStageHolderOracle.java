import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkResult;
import net.minecraft.server.level.GenerationChunkHolder;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ImposterProtoChunk;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import sun.misc.Unsafe;

/** Observe 26.3 generation-stage futures on the real holder. */
public class GenerationStageHolderOracle {
    static Method request;
    static Method complete;
    static ProtoChunk proto;
    static ImposterProtoChunk imposter;
    static LevelChunk levelChunk;

    static class Holder extends GenerationChunkHolder {
        int level;
        Holder(int level) { super(new ChunkPos(0, 0)); this.level = level; }
        @Override public int getTicketLevel() { return level; }
        @Override public int getQueueLevel() { return level; }
        @Override protected void addSaveDependency(CompletableFuture<?> future) {}
        void update(int next) { level = next; updateHighestAllowedStatus(null); }
        @SuppressWarnings("unchecked")
        CompletableFuture<ChunkResult<ChunkAccess>> future(ChunkStatus status) throws Exception {
            return (CompletableFuture<ChunkResult<ChunkAccess>>) request.invoke(this, status);
        }
        void finish(ChunkStatus status, ChunkAccess chunk) throws Exception {
            complete.invoke(this, status, chunk);
        }
    }

    static String state(CompletableFuture<ChunkResult<ChunkAccess>> future) {
        if (!future.isDone()) return "waiting";
        if (future.isCompletedExceptionally()) return "exception";
        var value = future.join().orElse(null);
        if (value == null) return "unavailable";
        if (value == imposter) return "imposter";
        if (value == proto) return "proto";
        if (value == levelChunk) return "level";
        return "other";
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        request = GenerationChunkHolder.class.getDeclaredMethod("getOrCreateFuture", ChunkStatus.class);
        request.setAccessible(true);
        complete = GenerationChunkHolder.class.getDeclaredMethod("completeFuture", ChunkStatus.class, ChunkAccess.class);
        complete.setAccessible(true);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (Unsafe) field.get(null);
        proto = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
        imposter = (ImposterProtoChunk) unsafe.allocateInstance(ImposterProtoChunk.class);
        levelChunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
        System.out.println("BEGIN_RESULT");

        for (int ticket : new int[] { Integer.MIN_VALUE, 30, 33, 34, 35, 36, 45, 46, Integer.MAX_VALUE }) {
            var holder = new Holder(ticket);
            holder.update(ticket);
            var states = new ArrayList<String>();
            for (var status : ChunkStatus.getStatusList()) states.add(state(holder.future(status)));
            System.out.println("levels|" + ticket + "|" + String.join(",", states));
        }

        for (int from : new int[] { 32, 33, 34, 35, 36, 43, 44, 45 }) {
            for (int to : new int[] { 32, 33, 34, 35, 36, 43, 44, 45 }) {
                var holder = new Holder(from);
                holder.update(from);
                var before = new ArrayList<CompletableFuture<ChunkResult<ChunkAccess>>>();
                var cancellations = new ArrayList<String>();
                for (var status : ChunkStatus.getStatusList()) {
                    var future = holder.future(status);
                    before.add(future);
                    if (!future.isDone()) future.thenAccept(value -> cancellations.add(status.getName()));
                }
                holder.update(to);
                var oldStates = new ArrayList<String>();
                var newStates = new ArrayList<String>();
                for (int i = 0; i < before.size(); i++) {
                    oldStates.add(state(before.get(i)));
                    newStates.add(state(holder.future(ChunkStatus.getStatusList().get(i))));
                }
                System.out.println("transition|" + from + "|" + to + "|" + String.join(",", cancellations)
                    + "|" + String.join(",", oldStates) + "|" + String.join(",", newStates));
            }
        }

        var both = new Holder(33);
        both.update(33);
        var light = both.future(ChunkStatus.INITIALIZE_LIGHT);
        var full = both.future(ChunkStatus.FULL);
        var events = new ArrayList<String>();
        light.thenAccept(value -> events.add("light:" + state(full)));
        full.thenAccept(value -> events.add("full:" + state(light)));
        both.update(35);
        System.out.println("demote|" + String.join(",", events) + "|" + state(light) + "|" + state(full)
            + "|" + (both.future(ChunkStatus.INITIALIZE_LIGHT) == both.future(ChunkStatus.FULL)));

        var partial = new Holder(33);
        partial.update(33);
        var partialLight = partial.future(ChunkStatus.INITIALIZE_LIGHT);
        var partialFull = partial.future(ChunkStatus.FULL);
        partial.update(34);
        System.out.println("partial|" + state(partialLight) + "|" + state(partialFull)
            + "|" + (partialLight == partial.future(ChunkStatus.INITIALIZE_LIGHT)));
        partial.update(35);
        System.out.println("partial-next|" + state(partialLight));

        var ready = new Holder(34);
        ready.update(34);
        var readyFuture = ready.future(ChunkStatus.INITIALIZE_LIGHT);
        ready.finish(ChunkStatus.INITIALIZE_LIGHT, proto);
        ready.update(35);
        var hidden = ready.future(ChunkStatus.INITIALIZE_LIGHT);
        ready.update(34);
        var restored = ready.future(ChunkStatus.INITIALIZE_LIGHT);
        boolean duplicateRejected = false;
        try { ready.finish(ChunkStatus.INITIALIZE_LIGHT, proto); }
        catch (InvocationTargetException error) { duplicateRejected = error.getCause() instanceof IllegalStateException; }
        System.out.println("completed|" + state(readyFuture) + "|" + state(hidden)
            + "|" + (readyFuture == restored) + "|" + duplicateRejected);

        var late = new Holder(34);
        late.update(34);
        var previous = late.future(ChunkStatus.INITIALIZE_LIGHT);
        late.update(35);
        late.update(34);
        var current = late.future(ChunkStatus.INITIALIZE_LIGHT);
        late.finish(ChunkStatus.INITIALIZE_LIGHT, proto);
        System.out.println("late|" + state(previous) + "|" + (previous != current) + "|" + state(current));

        var converted = new Holder(33);
        converted.update(33);
        for (var status : ChunkStatus.getStatusList()) {
            if (status != ChunkStatus.FULL) converted.finish(status, proto);
        }
        var oldLight = converted.future(ChunkStatus.INITIALIZE_LIGHT);
        var oldEmpty = converted.future(ChunkStatus.EMPTY);
        var oldFull = converted.future(ChunkStatus.FULL);
        converted.replaceProtoChunk(imposter);
        var newLight = converted.future(ChunkStatus.INITIALIZE_LIGHT);
        var newEmpty = converted.future(ChunkStatus.EMPTY);
        System.out.println("replace|" + state(oldLight) + "|" + state(newLight)
            + "|" + (oldLight != newLight) + "|" + (newLight == newEmpty)
            + "|" + (oldEmpty != newEmpty) + "|" + (oldFull == converted.future(ChunkStatus.FULL)));
        System.out.println("END_RESULT");
    }
}
