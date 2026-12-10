import java.lang.reflect.InvocationTargetException;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.levelgen.Heightmap;

public class NaturalSpawnPositionOracle {
    private static final class World extends ServerLevel {
        int minY;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public int getMinY() { return minY; }
    }

    private static final class Chunk extends LevelChunk {
        ChunkPos pos;
        int minY;
        int range;
        boolean invalid;
        Chunk() { super(null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return pos; }
        @Override public int getHeight(Heightmap.Types type, int x, int z) {
            if (type != Heightmap.Types.WORLD_SURFACE) throw new AssertionError(type);
            if (invalid) return minY - 2;
            return minY - 1 + Math.floorMod(Math.floorMod(x, 16) * 31
                + Math.floorMod(z, 16) * 17, range + 1);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var chunk = (Chunk) unsafe.allocateInstance(Chunk.class);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var sample = NaturalSpawner.class.getDeclaredMethod("getRandomPosWithin", Level.class, LevelChunk.class);
        sample.setAccessible(true);
        int[][] bounds = {{-64, 0}, {0, 16}, {32, 384}, {-2032, 32}};
        int[][] chunks = {{0, 0}, {-1, 3}, {1_875_000, -1_875_000}};
        for (int[] bound : bounds) {
            world.minY = chunk.minY = bound[0];
            chunk.range = bound[1];
            for (int[] coordinate : chunks) {
                chunk.pos = new ChunkPos(coordinate[0], coordinate[1]);
                for (long i = 0; i < 128; i++) {
                    long seed = i * 1_000_003L - 17;
                    var random = RandomSource.create(seed);
                    randomField.set(world, random);
                    chunk.invalid = false;
                    var pos = (BlockPos) sample.invoke(null, world, chunk);
                    System.out.printf("P %d %d %d %d %d %d %d %d %d%n", bound[0], bound[1],
                        coordinate[0], coordinate[1], seed, pos.getX(), pos.getY(), pos.getZ(), random.nextInt());
                }
                for (long seed : new long[] {0, 42, -1}) {
                    var random = RandomSource.create(seed);
                    randomField.set(world, random);
                    chunk.invalid = true;
                    try {
                        sample.invoke(null, world, chunk);
                        throw new AssertionError("invalid height accepted");
                    } catch (InvocationTargetException error) {
                        if (!(error.getCause() instanceof IllegalArgumentException)) throw error;
                    }
                    System.out.printf("E %d %d %d %d %d%n", bound[0], coordinate[0], coordinate[1],
                        seed, random.nextInt());
                }
            }
        }
    }
}
