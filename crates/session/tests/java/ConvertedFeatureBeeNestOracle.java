import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.*;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.BeehiveBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;

/** Exercise the real FULL-chunk block-entity path used by tree decorators. */
public class ConvertedFeatureBeeNestOracle {
    static PalettedContainerFactory factory;
    static class FakeLight extends ThreadedLevelLightEngine {
        FakeLight() { super(null, null, false, null, null); }
        @Override public void checkBlock(BlockPos pos) { }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { }
    }
    static class FakeCache extends ServerChunkCache {
        FakeLight light;
        FakeCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ThreadedLevelLightEngine getLightEngine() { return light; }
        @Override public void onSectionEmptinessChanged(int x, int y, int z, boolean empty) { }
    }
    static class FakeLevel extends ServerLevel {
        FakeCache cache;
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
        @Override public void updatePOIOnBlockStateChange(BlockPos p, BlockState a, BlockState b) { }
        @Override public RegistryAccess registryAccess() {
            return RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        }
    }
    static class FakeRegion extends WorldGenRegion {
        LevelChunk chunk;
        FakeRegion() { super(null, null, null, null); }
        @Override public boolean ensureCanWrite(BlockPos pos) { return true; }
        @Override public ChunkAccess getChunk(int x, int z) { return chunk; }
        @Override public ChunkAccess getChunk(int x, int z, ChunkStatus status, boolean create) {
            return chunk;
        }
    }
    @SuppressWarnings("unchecked")
    static Map<BlockPos, CompoundTag> pending(LevelChunk chunk) throws Exception {
        var field = ChunkAccess.class.getDeclaredField("pendingBlockEntities");
        field.setAccessible(true);
        return (Map<BlockPos, CompoundTag>) field.get(chunk);
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        level.cache = (FakeCache) unsafe.allocateInstance(FakeCache.class);
        level.cache.light = (FakeLight) unsafe.allocateInstance(FakeLight.class);
        var proto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        var shadow = new BlockPos(1, 8, 1);
        var placed = new BlockPos(2, 8, 1);
        var state = Blocks.BEE_NEST.defaultBlockState().setValue(BeehiveBlock.FACING, Direction.SOUTH);
        proto.getSection(0).setBlockState(shadow.getX(), shadow.getY(), shadow.getZ(), state, false);
        for (var pos : List.of(shadow, placed)) {
            var dummy = new CompoundTag();
            dummy.putString("id", "DUMMY");
            dummy.putInt("x", pos.getX());
            dummy.putInt("y", pos.getY());
            dummy.putInt("z", pos.getZ());
            proto.setBlockEntityNbt(dummy);
        }
        Heightmap.primeHeightmaps(proto, EnumSet.of(Heightmap.Types.WORLD_SURFACE,
            Heightmap.Types.OCEAN_FLOOR, Heightmap.Types.MOTION_BLOCKING,
            Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
        var full = new LevelChunk(level, proto, null);
        var initial = new BeehiveBlockEntity(shadow, state);
        initial.storeBee(BeehiveBlockEntity.Occupant.create(17));
        initial.storeBee(BeehiveBlockEntity.Occupant.create(18));
        full.setBlockEntity(initial);
        var region = (FakeRegion) unsafe.allocateInstance(FakeRegion.class);
        region.chunk = full;
        var levelField = WorldGenRegion.class.getDeclaredField("level");
        unsafe.putObject(region, unsafe.objectFieldOffset(levelField), level);
        var lines = new ArrayList<String>();
        lines.add("initial " + initial.getOccupantCount() + " " + pending(full).containsKey(shadow));
        region.setBlock(shadow, state, 18);
        var reset = (BeehiveBlockEntity) region.getBlockEntity(shadow);
        lines.add("reset " + (reset != initial) + " " + reset.getOccupantCount() + " "
            + pending(full).containsKey(shadow));
        reset.storeBee(BeehiveBlockEntity.Occupant.create(79));
        reset.storeBee(BeehiveBlockEntity.Occupant.create(103));
        lines.add("stored " + reset.getOccupantCount() + " " + pending(full).containsKey(shadow));
        region.setBlock(placed, state, 18);
        var fresh = (BeehiveBlockEntity) region.getBlockEntity(placed);
        lines.add("placed " + fresh.getOccupantCount() + " " + pending(full).containsKey(placed));
        fresh.storeBee(BeehiveBlockEntity.Occupant.create(12));
        fresh.storeBee(BeehiveBlockEntity.Occupant.create(34));
        fresh.storeBee(BeehiveBlockEntity.Occupant.create(56));
        lines.add("fresh_stored " + fresh.getOccupantCount() + " " + pending(full).containsKey(placed));
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
