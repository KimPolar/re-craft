import it.unimi.dsi.fastutil.longs.Long2BooleanMap;
import it.unimi.dsi.fastutil.longs.Long2ObjectMap;
import it.unimi.dsi.fastutil.longs.Long2ObjectOpenHashMap;
import it.unimi.dsi.fastutil.longs.LongOpenHashSet;
import it.unimi.dsi.fastutil.objects.Object2IntMap;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicReference;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.dedicated.DedicatedServer;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.thread.BlockableEventLoop;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatusTasks;
import net.minecraft.world.level.chunk.status.WorldGenContext;
import net.minecraft.world.level.levelgen.structure.Structure;
import net.minecraft.world.level.levelgen.structure.StructureCheck;
import net.minecraft.world.level.levelgen.structure.StructurePiece;
import net.minecraft.world.level.levelgen.structure.StructureStart;
import net.minecraft.world.level.levelgen.structure.pieces.PiecesContainer;
import net.minecraft.world.level.levelgen.structure.structures.BuriedTreasurePieces;
import net.minecraft.world.level.levelgen.structure.structures.BuriedTreasureStructure;
import sun.misc.Unsafe;

public class StructureLoadExecutorOracle {
    static Unsafe unsafe;

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    static StructureStart start(Structure structure, ChunkPos pos, int references, boolean valid)
            throws Exception {
        List<StructurePiece> pieces = valid
                ? List.of((StructurePiece) unsafe.allocateInstance(
                        BuriedTreasurePieces.BuriedTreasurePiece.class))
                : List.of();
        return new StructureStart(structure, pos, references, new PiecesContainer(pieces));
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (Unsafe) unsafeField.get(null);

        var server = (MinecraftServer) unsafe.allocateInstance(DedicatedServer.class);
        Queue<Runnable> pending = new ConcurrentLinkedQueue<>();
        set(MinecraftServer.class, server, "serverThread", Thread.currentThread());
        set(BlockableEventLoop.class, server, "pendingRunnables", pending);

        var check = (StructureCheck) unsafe.allocateInstance(StructureCheck.class);
        Long2ObjectMap<Object2IntMap<Structure>> loaded = new Long2ObjectOpenHashMap<>();
        set(StructureCheck.class, check, "loadedChunks", loaded);
        set(StructureCheck.class, check, "featureChecks", new HashMap<Structure, Long2BooleanMap>());
        set(StructureCheck.class, check, "chunksWithoutStartsInStorage", new LongOpenHashSet());
        var level = (ServerLevel) unsafe.allocateInstance(ServerLevel.class);
        set(ServerLevel.class, level, "server", server);
        set(ServerLevel.class, level, "structureCheck", check);

        var position = new ChunkPos(-3, 7);
        var chunk = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
        var starts = new HashMap<Structure, StructureStart>();
        set(ChunkAccess.class, chunk, "chunkPos", position);
        set(ChunkAccess.class, chunk, "structureStarts", starts);
        var a = (Structure) unsafe.allocateInstance(BuriedTreasureStructure.class);
        var b = (Structure) unsafe.allocateInstance(BuriedTreasureStructure.class);
        var invalid = (Structure) unsafe.allocateInstance(BuriedTreasureStructure.class);
        starts.put(a, start(a, position, 0, true));
        var newer = start(b, position, 2, true);
        var trace = new ArrayList<String>();
        var completed = new AtomicReference<CompletableFuture<ChunkAccess>>();
        var failure = new AtomicReference<Throwable>();
        var context = new WorldGenContext(level, null, null, null, null, null);
        Thread worker = new Thread(() -> {
            try {
                server.execute(() -> trace.add("before"));
                completed.set(ChunkStatusTasks.loadStructureStarts(context, null, null, chunk));
                server.execute(() -> trace.add("after"));
            } catch (Throwable error) {
                failure.set(error);
            }
        }, "structure-loader");
        worker.start();
        worker.join();
        if (failure.get() != null) throw new AssertionError(failure.get());
        boolean finished = completed.get().isDone() && completed.get().join() == chunk;
        int queued = pending.size();
        int before = loaded.size();
        starts.clear();
        starts.put(b, newer);
        starts.put(invalid, start(invalid, position, 9, false));
        newer.addReference();
        pending.remove().run();
        pending.remove().run();
        trace.add("load");
        pending.remove().run();
        var observed = loaded.get(position.pack());
        System.out.println("BEGIN_RESULT");
        System.out.println("stage|" + finished + "|" + queued + "|" + before);
        System.out.println("deferred|" + String.join(",", trace) + "|" + observed.size()
                + "|" + observed.getInt(b) + "|" + observed.containsKey(a)
                + "|" + observed.containsKey(invalid));
        System.out.println("END_RESULT");
    }
}
