import java.lang.reflect.Field;
import net.minecraft.ReportedException;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.util.StaticCache2D;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkPyramid;
import net.minecraft.world.level.chunk.status.ChunkStatus;

/** Check which chunks the real 26.3 WorldGenRegion can use during FEATURES. */
public class AuxiliaryLightRegionOracle {
    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    static boolean unavailable(WorldGenRegion region, int x, boolean create) {
        try {
            region.getChunk(x, 0, ChunkStatus.EMPTY, create);
            return false;
        } catch (ReportedException expected) {
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var center = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
        var neighbor = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
        var saved = new LevelChunk[10];
        set(ChunkAccess.class, center, "chunkPos", new ChunkPos(0, 0));
        set(ChunkAccess.class, neighbor, "chunkPos", new ChunkPos(1, 0));
        for (int x = 2; x < saved.length; x++) {
            saved[x] = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            set(ChunkAccess.class, saved[x], "chunkPos", new ChunkPos(x, 0));
        }
        var region = (WorldGenRegion) unsafe.allocateInstance(WorldGenRegion.class);
        set(WorldGenRegion.class, region, "center", center);
        var step = ChunkPyramid.GENERATION_PYRAMID.getStepTo(ChunkStatus.FEATURES);
        set(WorldGenRegion.class, region, "generatingStep", step);
        StaticCache2D<ChunkAccess> withoutSaved = StaticCache2D.create(0, 0, 9, (x, z) ->
            z != 0 ? null : x == 0 ? center : x == 1 ? neighbor : null);
        set(WorldGenRegion.class, region, "cache", withoutSaved);
        boolean centerFound = region.getChunk(0, 0) == center;
        boolean neighborFound = region.getChunk(1, 0) == neighbor;
        boolean noFallback = unavailable(region, 2, false) && unavailable(region, 2, true);
        StaticCache2D<ChunkAccess> withSaved = StaticCache2D.create(0, 0, 9, (x, z) ->
            z != 0 ? null : x == 0 ? center : x == 1 ? neighbor
                : x >= 2 && x < saved.length ? saved[x] : null);
        set(WorldGenRegion.class, region, "cache", withSaved);
        boolean capturedSavedFound = region.getChunk(2, 0) == saved[2];
        boolean beyondRadiusUnavailable = unavailable(region, 9, false)
            && unavailable(region, 9, true);
        out.println("BEGIN_RESULT");
        out.println("center=" + centerFound);
        out.println("neighbor=" + neighborFound);
        out.println("uncaptured-unavailable=" + noFallback);
        out.println("captured-saved=" + capturedSavedFound);
        out.println("direct-radius=" + step.directDependencies().getRadius());
        out.println("write-radius=" + step.blockStateWriteRadius());
        out.println("distance-four=" + (region.getChunk(4, 0) == saved[4]));
        out.println("distance-eight=" + (region.getChunk(8, 0) == saved[8]));
        out.println("distance-nine-unavailable=" + beyondRadiusUnavailable);
        out.println("END_RESULT");
    }
}
