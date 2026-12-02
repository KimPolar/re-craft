import java.lang.reflect.Field;
import java.lang.reflect.Method;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.levelgen.structure.BoundingBox;

/** Observe the actual biome-decoration clip with synthetic, non-upgrading chunks. */
public final class StructureWritableClipOracle {
    private static void set(Object target, String name, Object value) throws Exception {
        Field field = ChunkAccess.class.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        Method writable = ChunkGenerator.class.getDeclaredMethod("getWritableArea", ChunkAccess.class);
        writable.setAccessible(true);
        int[] xs = {-2048, -1, 0, 1, 2048};
        int[] zs = {-513, -1, 0, 1, 513};
        int[][] heights = {{-64, 384}, {0, 256}, {-32, 64}};
        boolean horizontalIsChunk = true;
        out.println("BEGIN_RESULT");
        for (int x : xs) for (int z : zs) for (int[] height : heights) {
            var chunk = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
            set(chunk, "chunkPos", new ChunkPos(x, z));
            set(chunk, "levelHeightAccessor", LevelHeightAccessor.create(height[0], height[1]));
            var clip = (BoundingBox) writable.invoke(null, chunk);
            out.printf("C %d %d %d %d %d %d %d %d %d %d%n", x, z, height[0], height[1],
                    clip.minX(), clip.minY(), clip.minZ(), clip.maxX(), clip.maxY(), clip.maxZ());
            for (int dx = -1; dx <= 16; dx++) for (int dz = -1; dz <= 16; dz++) {
                int blockX = x * 16 + dx;
                int blockZ = z * 16 + dz;
                boolean inside = clip.isInside(blockX, clip.minY(), blockZ);
                boolean inChunk = Math.floorDiv(blockX, 16) == x && Math.floorDiv(blockZ, 16) == z;
                horizontalIsChunk &= inside == inChunk;
            }
        }
        out.println("W " + horizontalIsChunk);
        out.println("END_RESULT");
    }
}
