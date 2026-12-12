import java.io.PrintStream;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.status.ChunkPyramid;
import net.minecraft.world.level.material.Fluids;

/** Observe Level's bounds checks before any chunk can be fetched. */
public class LevelBoundsOracle {
    static final class MissingChunk extends RuntimeException {}

    static final class World extends ServerLevel {
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return -64; }
        @Override public int getHeight() { return 384; }
        @Override public LevelChunk getChunk(int x, int z) { throw new MissingChunk(); }
    }

    public static void main(String[] args) throws Exception {
        PrintStream output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        int chunkLimit = ChunkPyramid.MAX_CHUNK_COORDINATE_VALUE;
        int min = -chunkLimit * 16;
        int max = chunkLimit * 16 + 15;
        int[][] positions = {
            {0, 0}, {-1, -1}, {min - 1, 0}, {min, 0}, {max, 0}, {max + 1, 0},
            {0, min - 1}, {0, min}, {0, max}, {0, max + 1},
            {Integer.MIN_VALUE, Integer.MAX_VALUE}
        };
        output.println("limit " + chunkLimit);
        for (int[] xz : positions) {
            for (int y : new int[] {-65, -64, 0, 319, 320}) {
                var pos = new BlockPos(xz[0], y, xz[1]);
                String block;
                try {
                    if (!world.getBlockState(pos).is(Blocks.VOID_AIR)) throw new AssertionError(pos);
                    block = "void";
                } catch (MissingChunk missing) {
                    block = "missing";
                }
                String fluid;
                try {
                    if (!world.getFluidState(pos).is(Fluids.EMPTY)) throw new AssertionError(pos);
                    fluid = "empty";
                } catch (MissingChunk missing) {
                    fluid = "missing";
                }
                boolean rejected = block.equals("void")
                        && !world.setBlock(pos, Blocks.STONE.defaultBlockState(), 2, 0);
                output.printf("%d %d %d %s %s %s%n", xz[0], y, xz[1], block, fluid, rejected);
            }
        }
    }
}
