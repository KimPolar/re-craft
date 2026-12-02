import java.util.*;
import java.lang.reflect.Proxy;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.PotentSulfurState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.storage.LevelData;

/** Verify protochunk placeholders and their LevelChunk conversion in 26.3. */
public class InterruptedSulfurOracle {
    static PalettedContainerFactory factory;
    static class FakeLight extends ThreadedLevelLightEngine {
        FakeLight() { super(null, null, false, null, null); }
        @Override public void checkBlock(BlockPos pos) { throw new AssertionError("unexpected light check"); }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { throw new AssertionError("unexpected section change"); }
    }
    static class FakeCache extends ServerChunkCache {
        FakeLight light;
        FakeCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ThreadedLevelLightEngine getLightEngine() { return light; }
        @Override public void onSectionEmptinessChanged(int x, int y, int z, boolean empty) { }
    }
    static class FakeLevel extends ServerLevel {
        FakeCache cache;
        LevelData data;
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
        @Override public LevelData getLevelData() { return data; }
        @Override public void updatePOIOnBlockStateChange(BlockPos pos, BlockState old, BlockState next) { }
        @Override public RegistryAccess registryAccess() {
            return RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        }
    }
    static class FakeRegion extends WorldGenRegion {
        ChunkAccess chunk;
        FakeRegion() { super(null, null, null, null); }
        @Override public boolean ensureCanWrite(BlockPos pos) { return true; }
        @Override public ChunkAccess getChunk(int x, int z) { return chunk; }
        @Override public ChunkAccess getChunk(int x, int z, ChunkStatus status, boolean create) { return chunk; }
    }
    @SuppressWarnings("unchecked")
    static Map<BlockPos, CompoundTag> pending(ChunkAccess chunk) throws Exception {
        var field = ChunkAccess.class.getDeclaredField("pendingBlockEntities");
        field.setAccessible(true);
        return (Map<BlockPos, CompoundTag>) field.get(chunk);
    }
    static String order(Collection<BlockPos> positions) {
        return String.join(",", positions.stream().map(pos -> Integer.toString(pos.getX())).toList());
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
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        level.cache = (FakeCache) unsafe.allocateInstance(FakeCache.class);
        level.cache.light = (FakeLight) unsafe.allocateInstance(FakeLight.class);
        level.data = (LevelData) Proxy.newProxyInstance(LevelData.class.getClassLoader(),
            new Class<?>[] { LevelData.class }, (object, method, values) -> {
                if (method.getName().equals("getGameTime")) return 100L;
                throw new UnsupportedOperationException(method.getName());
            });
        var proto = new ProtoChunk(new ChunkPos(1, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        var positions = List.of(new BlockPos(16, 7, 0), new BlockPos(17, 7, 0), new BlockPos(18, 7, 0));
        for (var pos : positions) proto.setBlockState(pos, Blocks.STONE.defaultBlockState(), 2);
        var region = (FakeRegion) unsafe.allocateInstance(FakeRegion.class);
        region.chunk = proto;
        var levelField = WorldGenRegion.class.getDeclaredField("level");
        unsafe.putObject(region, unsafe.objectFieldOffset(levelField), level);
        var dry = Blocks.POTENT_SULFUR.defaultBlockState().setValue(PotentSulfurBlock.STATE, PotentSulfurState.DRY);
        var wet = Blocks.POTENT_SULFUR.defaultBlockState().setValue(PotentSulfurBlock.STATE, PotentSulfurState.WET);
        var dormant = Blocks.POTENT_SULFUR.defaultBlockState().setValue(PotentSulfurBlock.STATE, PotentSulfurState.DORMANT);
        var continuous = Blocks.POTENT_SULFUR.defaultBlockState().setValue(PotentSulfurBlock.STATE, PotentSulfurState.CONTINUOUS);
        region.setBlock(positions.get(0), dry, 2);
        region.setBlock(positions.get(0), dry, 2);
        region.setBlock(positions.get(1), wet, 2);
        region.setBlock(positions.get(0), dormant, 2);
        region.setBlock(positions.get(2), continuous, 2);
        var protoOrder = order(proto.getBlockEntitiesPos());
        var states = String.join(",", positions.stream().map(pos ->
            proto.getBlockState(pos).getValue(PotentSulfurBlock.STATE).getSerializedName()).toList());
        var full = new LevelChunk(level, proto, null);
        region.chunk = full;
        var fullPendingOrder = order(pending(full).keySet());
        var idsAfter = new ArrayList<String>();
        for (var pos : positions) {
            var entity = region.getBlockEntity(pos);
            if (entity == null) throw new AssertionError("missing sulfur entity at " + pos);
            idsAfter.add(BuiltInRegistries.BLOCK_ENTITY_TYPE.getKey(entity.getType()).toString());
        }
        out.println("BEGIN_RESULT");
        out.println("states " + states);
        out.println("proto_order " + protoOrder);
        out.println("converted_pending " + fullPendingOrder);
        out.println("promoted " + String.join(",", idsAfter));
        out.println("remaining " + pending(full).size());
        out.println("END_RESULT");
    }
}
