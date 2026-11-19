import it.unimi.dsi.fastutil.longs.Long2ObjectLinkedOpenHashMap;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ChunkResult;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.LevelChunk;
import sun.misc.Unsafe;

/** Compare the callback used after a simulation ticket selects a chunk. */
public final class RandomTickHolderOracle {
    private static Unsafe unsafe;

    private static void field(Class<?> owner, Object instance, String name, Object value)
            throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(instance, value);
    }

    private static CompletableFuture<ChunkResult<LevelChunk>> future(String state, LevelChunk chunk) {
        return switch (state) {
            case "waiting" -> new CompletableFuture<>();
            case "unavailable" -> CompletableFuture.completedFuture(ChunkHolder.UNLOADED_LEVEL_CHUNK);
            case "ready" -> CompletableFuture.completedFuture(ChunkResult.of(chunk));
            default -> throw new IllegalArgumentException(state);
        };
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (Unsafe) unsafeField.get(null);

        var map = (ChunkMap) unsafe.allocateInstance(ChunkMap.class);
        var visible = new Long2ObjectLinkedOpenHashMap<ChunkHolder>();
        field(ChunkMap.class, map, "visibleChunkMap", visible);
        var callback = ChunkMap.class.getDeclaredMethod(
            "lambda$forEachBlockTickingChunk$0", Consumer.class, long.class);
        callback.setAccessible(true);
        long position = ChunkPos.pack(0, 0);
        var chunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);

        System.out.println("BEGIN_RESULT");
        for (var block : new String[] {"waiting", "unavailable", "ready"}) {
            for (var entity : new String[] {"waiting", "unavailable", "ready"}) {
                var holder = (ChunkHolder) unsafe.allocateInstance(ChunkHolder.class);
                field(ChunkHolder.class, holder, "tickingChunkFuture", future(block, chunk));
                field(ChunkHolder.class, holder, "entityTickingChunkFuture", future(entity, chunk));
                visible.put(position, holder);
                var selected = new ArrayList<LevelChunk>();
                callback.invoke(map, (Consumer<LevelChunk>) selected::add, position);
                System.out.println(block + " " + entity + " " + (selected.size() == 1));
            }
        }
        System.out.println("END_RESULT");
    }
}
