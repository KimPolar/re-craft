import java.lang.reflect.Field;
import java.lang.reflect.Modifier;
import java.util.ArrayList;
import net.minecraft.ReportedException;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.util.StaticCache2D;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkPyramid;
import net.minecraft.world.level.chunk.status.ChunkStatus;

/** Check which chunks the real 26.3 WorldGenRegion can use during FEATURES. */
public class AuxiliaryLightRegionOracle {
    static class RecordingProto extends ProtoChunk {
        Entity added;
        int additions;
        RecordingProto() { super(null, null, null, null, null); }
        @Override public void addEntity(Entity entity) { added = entity; additions++; }
    }

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    static ArrayList<Object> instanceFields(Object target) throws Exception {
        var values = new ArrayList<Object>();
        for (var type = target.getClass(); type != null; type = type.getSuperclass()) {
            for (var field : type.getDeclaredFields()) {
                if (!Modifier.isStatic(field.getModifiers())) {
                    field.setAccessible(true);
                    values.add(field.get(target));
                }
            }
        }
        return values;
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
        var four = (RecordingProto) unsafe.allocateInstance(RecordingProto.class);
        var eight = (RecordingProto) unsafe.allocateInstance(RecordingProto.class);
        set(ChunkAccess.class, four, "chunkPos", new ChunkPos(4, 0));
        set(ChunkAccess.class, eight, "chunkPos", new ChunkPos(8, 0));
        set(ProtoChunk.class, four, "status", ChunkStatus.FULL);
        StaticCache2D<ChunkAccess> withEntities = StaticCache2D.create(0, 0, 9, (x, z) ->
            z != 0 ? null : x == 0 ? center : x == 1 ? neighbor
                : x == 4 ? four : x == 8 ? eight : x >= 2 && x < saved.length ? saved[x] : null);
        var entity = (ItemEntity) unsafe.allocateInstance(ItemEntity.class);
        set(WorldGenRegion.class, region, "cache", withEntities);
        set(Entity.class, entity, "blockPosition", new BlockPos(64, 0, 0));
        boolean entityAtFour = region.addFreshEntity(entity) && four.additions == 1
            && four.added == entity && four.getPersistedStatus() == ChunkStatus.FULL;
        set(Entity.class, entity, "blockPosition", new BlockPos(128, 0, 0));
        boolean entityAtEight = region.addFreshEntity(entity) && eight.additions == 1 && eight.added == entity;
        set(Entity.class, entity, "blockPosition", new BlockPos(144, 0, 0));
        boolean entityBeyondRadius = false;
        try { region.addFreshEntity(entity); } catch (ReportedException expected) { entityBeyondRadius = true; }
        set(WorldGenRegion.class, region, "cache", withoutSaved);
        set(Entity.class, entity, "blockPosition", new BlockPos(64, 0, 0));
        boolean uncapturedEntity = false;
        try { region.addFreshEntity(entity); } catch (ReportedException expected) { uncapturedEntity = true; }
        set(WorldGenRegion.class, region, "cache", withSaved);
        var levelBefore = instanceFields(saved[4]);
        boolean levelChunkIgnoresEntity = region.addFreshEntity(entity)
            && levelBefore.equals(instanceFields(saved[4]));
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
        out.println("entity-full-proto-distance-four=" + entityAtFour);
        out.println("entity-distance-eight=" + entityAtEight);
        out.println("entity-distance-nine-unavailable=" + entityBeyondRadius);
        out.println("uncaptured-entity-unavailable=" + uncapturedEntity);
        out.println("level-chunk-ignores-entity=" + levelChunkIgnoresEntity);
        out.println("END_RESULT");
    }
}
