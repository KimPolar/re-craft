import java.util.*;
import java.lang.reflect.Proxy;
import java.util.concurrent.atomic.AtomicLong;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.ChestBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.storage.LevelData;
import net.minecraft.world.ticks.LevelChunkTicks;
import net.minecraft.world.ticks.WorldGenTickAccess;

/** Compare feature-time chest lookups and same-state writes on a FULL chunk. */
public class ConvertedFeatureChestOracle {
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
        @Override public void updatePOIOnBlockStateChange(BlockPos pos, BlockState before, BlockState after) { }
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
        var queued = new BlockPos(2, 8, 1);
        var absent = new BlockPos(3, 8, 1);
        var placed = new BlockPos(4, 8, 1);
        for (var pos : List.of(shadow, queued, absent))
            proto.getSection(0).setBlockState(pos.getX(), pos.getY(), pos.getZ(),
                Blocks.CHEST.defaultBlockState(), false);
        for (var pos : List.of(shadow, queued, placed)) {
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
        var loot = ResourceKey.create(Registries.LOOT_TABLE, Identifier.parse("minecraft:chests/simple_dungeon"));
        var initial = new ChestBlockEntity(shadow, Blocks.CHEST.defaultBlockState());
        initial.setLootTable(loot, 37L);
        full.setBlockEntity(initial);
        var region = (FakeRegion) unsafe.allocateInstance(FakeRegion.class);
        region.chunk = full;
        var levelField = WorldGenRegion.class.getDeclaredField("level");
        unsafe.putObject(region, unsafe.objectFieldOffset(levelField), level);
        var levelData = (LevelData) Proxy.newProxyInstance(LevelData.class.getClassLoader(),
            new Class<?>[] { LevelData.class }, (object, method, values) -> {
                if (method.getName().equals("getGameTime")) return 100L;
                throw new UnsupportedOperationException(method.getName());
            });
        for (var entry : Map.of(
                "levelData", (Object) levelData,
                "subTickCount", new AtomicLong(),
                "fluidTicks", new WorldGenTickAccess<Fluid>(pos -> full.getFluidTicks())).entrySet()) {
            var field = WorldGenRegion.class.getDeclaredField(entry.getKey());
            unsafe.putObject(region, unsafe.objectFieldOffset(field), entry.getValue());
        }
        full.unpackTicks(100);
        var lines = new ArrayList<String>();
        lines.add("initial_loot " + (initial.getLootTable() != null));
        boolean a = region.getBlockEntity(shadow) instanceof ChestBlockEntity;
        boolean b = region.getBlockEntity(queued) instanceof ChestBlockEntity;
        boolean c = region.getBlockEntity(absent) instanceof ChestBlockEntity;
        lines.add("lookup " + a + " " + b + " " + c);
        lines.add("pending_after_lookup " + pending(full).containsKey(shadow) + " " + pending(full).containsKey(queued));
        region.setBlock(shadow, Blocks.CHEST.defaultBlockState(), 18);
        var replaced = (ChestBlockEntity) region.getBlockEntity(shadow);
        lines.add("rewrite_loot " + (replaced.getLootTable() != null));
        lines.add("pending_after_rewrite " + pending(full).containsKey(shadow));
        replaced.setLootTable(loot, 79L);
        lines.add("new_loot " + (replaced.getLootTable() != null) + " " + (replaced.getLootTableSeed() == 79L));
        ((SimpleWaterloggedBlock) Blocks.CHEST).placeLiquid(region, shadow,
            Blocks.CHEST.defaultBlockState(), Fluids.WATER.defaultFluidState());
        var waterlogged = (ChestBlockEntity) region.getBlockEntity(shadow);
        lines.add("waterlog_reset " + (waterlogged != replaced) + " " + (waterlogged.getLootTable() == null));
        var waterTick = ((LevelChunkTicks<Fluid>) full.getFluidTicks()).poll();
        lines.add("water_tick " + waterTick.triggerTick() + " " + waterTick.subTickOrder());
        var buried = ResourceKey.create(Registries.LOOT_TABLE, Identifier.parse("minecraft:chests/buried_treasure"));
        var treasure = (ChestBlockEntity) region.getBlockEntity(queued);
        treasure.setLootTable(buried, 103L);
        lines.add("treasure_loot " + buried.equals(treasure.getLootTable()) + " " + (treasure.getLootTableSeed() == 103L));
        region.setBlock(placed, Blocks.CHEST.defaultBlockState(), 18);
        lines.add("placed_pending " + pending(full).containsKey(placed));
        var pieceClass = Class.forName("net.minecraft.world.level.levelgen.structure.structures.OceanRuinPieces$OceanRuinPiece");
        var piece = unsafe.allocateInstance(pieceClass);
        var large = pieceClass.getDeclaredField("isLarge");
        unsafe.putBoolean(piece, unsafe.objectFieldOffset(large), true);
        var marker = pieceClass.getDeclaredMethod("handleDataMarker", String.class, BlockPos.class,
            ServerLevelAccessor.class, RandomSource.class, BoundingBox.class);
        marker.setAccessible(true);
        marker.invoke(piece, "chest", queued, region, new WorldgenRandom(new XoroshiroRandomSource(31415L)),
            new BoundingBox(0, 0, 0, 15, 15, 15));
        var ruin = (ChestBlockEntity) region.getBlockEntity(queued);
        var ruinTable = ResourceKey.create(Registries.LOOT_TABLE, Identifier.parse("minecraft:chests/underwater_ruin_big"));
        lines.add("ruin_loot " + ruinTable.equals(ruin.getLootTable()) + " " + ruin.getLootTableSeed());
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
