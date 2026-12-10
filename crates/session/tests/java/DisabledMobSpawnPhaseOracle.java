import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.util.Util;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.chunk.LevelChunk;

public class DisabledMobSpawnPhaseOracle {
    private static final class Strike extends RuntimeException {
        final BlockPos position;
        Strike(BlockPos position) { this.position = position.immutable(); }
    }

    private static final class World extends ServerLevel {
        boolean rain;
        boolean thunder;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        void setPositionSeed(int seed) { randValue = seed; }
        @Override public boolean isRaining() { return rain; }
        @Override public boolean isThundering() { return thunder; }
        @Override protected BlockPos findLightningTargetAround(BlockPos pos) { throw new Strike(pos); }
    }

    private static final class Chunk extends LevelChunk {
        ChunkPos pos;
        int index;
        Chunk() { super(null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return pos; }
    }

    private static String coords(BlockPos pos) {
        return pos.getX() + "," + pos.getY() + "," + pos.getZ();
    }

    private static long lightningSeed(List<Chunk> original) {
        for (long seed = 0; seed < 1_000_000; seed++) {
            var random = RandomSource.create(seed);
            var chunks = new ArrayList<>(original);
            Util.shuffle(chunks, random);
            for (var ignored : chunks) {
                if (random.nextInt(100_000) == 0) return seed;
            }
        }
        throw new AssertionError("missing lightning seed");
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var original = new ArrayList<Chunk>();
        int[][] coordinates = {{-2, 3}, {0, 0}, {5, -7}, {-1, -1}};
        for (int i = 0; i < coordinates.length; i++) {
            var chunk = (Chunk) unsafe.allocateInstance(Chunk.class);
            chunk.pos = new ChunkPos(coordinates[i][0], coordinates[i][1]);
            chunk.index = i;
            original.add(chunk);
        }
        long[] seeds = {0, 1, -1, 42, 123456789, lightningSeed(original)};
        for (long seed : seeds) {
            for (int positionSeed : new int[] {0, 123}) {
                for (int weather = 0; weather < 4; weather++) {
                    for (int mask : new int[] {0, 5, 15}) {
                        var chunks = new ArrayList<>(original);
                        var random = RandomSource.create(seed);
                        randomField.set(world, random);
                        world.setPositionSeed(positionSeed);
                        world.rain = (weather & 1) != 0;
                        world.thunder = (weather & 2) != 0;
                        Util.shuffle(chunks, random);
                        var order = new StringBuilder();
                        var visits = new StringBuilder();
                        for (var chunk : chunks) {
                            if (!order.isEmpty()) order.append(',');
                            order.append(chunk.index);
                        }
                        String strike = "-";
                        for (var chunk : chunks) {
                            if ((mask & (1 << chunk.index)) == 0) continue;
                            if (!visits.isEmpty()) visits.append(',');
                            visits.append(chunk.index);
                            try {
                                world.tickThunder(chunk);
                            } catch (Strike error) {
                                strike = coords(error.position);
                                break;
                            }
                        }
                        int nextRandom = random.nextInt();
                        var nextPosition = world.getBlockRandomPos(0, 0, 0, 15);
                        System.out.printf("S %d %d %d %d %s %s %s %d %s%n", seed, positionSeed,
                            weather, mask, order, visits.isEmpty() ? "-" : visits, strike,
                            nextRandom, coords(nextPosition));
                    }
                }
            }
        }
    }
}
