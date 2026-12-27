import it.unimi.dsi.fastutil.ints.Int2ObjectOpenHashMap;
import java.lang.reflect.Field;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import sun.misc.Unsafe;

/** Calls the installed server's actual ID allocator with synthetic tracking maps. */
public final class EntityIdOracle {
    private record Fixture(ServerLevel level, Int2ObjectOpenHashMap<Object> tracked) {}

    private static Fixture level(Unsafe unsafe) throws Exception {
        ServerLevel level = (ServerLevel) unsafe.allocateInstance(ServerLevel.class);
        ServerChunkCache cache = (ServerChunkCache) unsafe.allocateInstance(ServerChunkCache.class);
        ChunkMap map = (ChunkMap) unsafe.allocateInstance(ChunkMap.class);
        var tracked = new Int2ObjectOpenHashMap<Object>();
        unsafe.putObject(map, unsafe.objectFieldOffset(ChunkMap.class.getDeclaredField("entityMap")), tracked);
        unsafe.putObject(cache, unsafe.objectFieldOffset(ServerChunkCache.class.getDeclaredField("chunkMap")), map);
        unsafe.putObject(level, unsafe.objectFieldOffset(ServerLevel.class.getDeclaredField("chunkSource")), cache);
        return new Fixture(level, tracked);
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        Unsafe unsafe = (Unsafe) unsafeField.get(null);
        Fixture[] levels = {level(unsafe), level(unsafe)};
        Field counterField = ServerLevel.class.getDeclaredField("ENTITY_COUNTER");
        counterField.setAccessible(true);
        AtomicInteger counter = (AtomicInteger) counterField.get(null);
        int[] starts = {0, 1, -1, -3, Integer.MAX_VALUE - 2, Integer.MAX_VALUE,
                Integer.MIN_VALUE, 39};
        for (int scenario = 0; scenario < starts.length; ++scenario) {
            counter.set(starts[scenario]);
            for (Fixture fixture : levels) fixture.tracked().clear();
            for (int index = 0; index < 32; ++index) {
                int level = index % 2;
                var tracked = levels[level].tracked();
                int next = counter.get() + 1;
                if (index % 3 == 0 && next != 0) tracked.put(next, null);
                if (index % 7 == 0 && next != -1) tracked.put(next + 1, null);
                int[] values = tracked.keySet().toIntArray();
                Arrays.sort(values);
                String occupied = values.length == 0 ? "-" :
                        Arrays.stream(values).mapToObj(Integer::toString).reduce((a, b) -> a + "," + b).orElseThrow();
                int id = levels[level].level().getNextEntityId();
                output.println("I " + scenario + " " + starts[scenario] + " " + level + " " + occupied + " " + id);
            }
        }
    }
}
