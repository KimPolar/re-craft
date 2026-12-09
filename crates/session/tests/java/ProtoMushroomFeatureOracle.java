import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.HashMap;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.core.SectionPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.LightChunkGetter;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.SimpleBlockFeature;
import net.minecraft.world.level.levelgen.feature.stateproviders.BlockStateProvider;
import net.minecraft.world.level.lighting.LevelLightEngine;

// Run Java's SimpleBlockFeature and actual pre-light ProtoChunk callbacks.
public class ProtoMushroomFeatureOracle {
    static class RecordingLight extends LevelLightEngine {
        int checks, statuses;
        RecordingLight() { super(null, false, false); }
        @Override public void checkBlock(BlockPos pos) { checks++; }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { statuses++; }
    }

    static String height(ProtoChunk chunk, Heightmap.Types type) {
        for (var entry : chunk.getHeightmaps()) {
            if (entry.getKey() == type) return Integer.toString(entry.getValue().getFirstAvailable(0, 8));
        }
        return "-";
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        String color = args[0], air = args[1];
        boolean empty = Boolean.parseBoolean(args[2]);
        boolean override = Boolean.parseBoolean(args[3]);
        int count = Integer.parseInt(args[4]);
        int brightness = Integer.parseInt(args[5]);
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        var stoneTags = new ArrayList<net.minecraft.tags.TagKey<Block>>();
        stoneTags.add(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP);
        stoneTags.add(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES);
        if (!empty && override) stoneTags.add(BlockTags.OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT);
        bind.invoke(Blocks.STONE.builtInRegistryHolder(), stoneTags);
        bind.invoke(Blocks.VOID_AIR.builtInRegistryHolder(), empty && override
            ? List.of(BlockTags.OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT) : List.of());
        bind.invoke(Blocks.AIR.builtInRegistryHolder(), List.of());
        bind.invoke(Blocks.CAVE_AIR.builtInRegistryHolder(), List.of());
        bind.invoke(Blocks.BROWN_MUSHROOM.builtInRegistryHolder(), List.of());
        bind.invoke(Blocks.RED_MUSHROOM.builtInRegistryHolder(), List.of());

        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) f.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var chunk = new ProtoChunk(new ChunkPos(1, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        chunk.setPersistedStatus(ChunkStatus.TERRAIN);
        BlockState initial = switch (air) {
            case "cave_air" -> Blocks.CAVE_AIR.defaultBlockState();
            case "void_air" -> Blocks.VOID_AIR.defaultBlockState();
            default -> Blocks.AIR.defaultBlockState();
        };
        for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++) {
            var state = !empty && y < 8 ? Blocks.STONE.defaultBlockState() : initial;
            chunk.getSection(0).setBlockState(x, y, z, state, false);
        }
        Heightmap.primeHeightmaps(chunk, EnumSet.of(Heightmap.Types.WORLD_SURFACE_WG,
            Heightmap.Types.OCEAN_FLOOR_WG));
        var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
        chunk.setLightEngine(light);
        var target = new BlockPos(16, empty ? 0 : 8, 8);
        int[] reads = {0}, writes = {0};
        var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (proxy, method, values) -> {
                if (method.getName().equals("getBlockState")) return chunk.getBlockState((BlockPos) values[0]);
                if (method.getName().equals("getRawBrightness")) {
                    if ((int) values[1] != 0) throw new AssertionError("unexpected sky subtraction");
                    reads[0]++;
                    return brightness;
                }
                if (method.getName().equals("setBlock")) {
                    var pos = (BlockPos) values[0];
                    var state = (BlockState) values[1];
                    int flags = (int) values[2];
                    if (flags != 2) throw new AssertionError("unexpected feature flags");
                    var old = chunk.setBlockState(pos, state, flags);
                    if (old != state) writes[0]++;
                    var mark = state.getPostProcessPos(chunk, pos);
                    if (mark != null) chunk.markPosForPostProcessing(mark);
                    return true;
                }
                throw new UnsupportedOperationException(method.toString());
            });
        var mushroom = color.equals("red") ? Blocks.RED_MUSHROOM : Blocks.BROWN_MUSHROOM;
        var feature = new SimpleBlockFeature(BlockStateProvider.of(mushroom));
        var random = new WorldgenRandom(new XoroshiroRandomSource(33));
        boolean placed = false;
        for (int i = 0; i < count; i++) placed |= feature.place(world, null, random, target);
        var marks = chunk.getPostProcessing()[0];
        var state = chunk.getBlockState(target);
        out.println("BEGIN_RESULT");
        out.printf("M %s %s %s %s %d %d %s %d %d %d %d %d %s %s %s %s %s %s %s%n",
            color, air, empty, override, count, brightness, placed, reads[0], writes[0],
            light.checks, light.statuses, marks == null ? 0 : marks.size(),
            BuiltInRegistries.BLOCK.getKey(state.getBlock()),
            height(chunk, Heightmap.Types.WORLD_SURFACE_WG), height(chunk, Heightmap.Types.OCEAN_FLOOR_WG),
            height(chunk, Heightmap.Types.WORLD_SURFACE), height(chunk, Heightmap.Types.OCEAN_FLOOR),
            height(chunk, Heightmap.Types.MOTION_BLOCKING), height(chunk, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
        if (args.length > 6 && args[6].startsWith("activate")) {
            boolean sky = args[6].equals("activate-sky");
            var chunks = new HashMap<ChunkPos, ProtoChunk>();
            for (int x = -1; x <= 2; x++) for (int z = -1; z <= 1; z++) {
                var position = new ChunkPos(x, z);
                var current = position.equals(new ChunkPos(1, 0)) ? chunk :
                    new ProtoChunk(position, UpgradeData.EMPTY, LevelHeightAccessor.create(0, 16), factory, null);
                if (current != chunk) {
                    current.setPersistedStatus(ChunkStatus.TERRAIN);
                    for (int y = 0; y < 16; y++) for (int bz = 0; bz < 16; bz++) for (int bx = 0; bx < 16; bx++) {
                        var block = x == 0 && z == 0 && y >= 8 ? Blocks.AIR : Blocks.STONE;
                        current.getSection(0).setBlockState(bx, y, bz, block.defaultBlockState(), false);
                    }
                }
                current.initializeLightSources();
                chunks.put(position, current);
            }
            var worldView = new BlockGetter() {
                public int getMinY() { return 0; }
                public int getHeight() { return 16; }
                public net.minecraft.world.level.block.entity.BlockEntity getBlockEntity(BlockPos pos) { return null; }
                public BlockState getBlockState(BlockPos pos) {
                    var current = chunks.get(new ChunkPos(Math.floorDiv(pos.getX(), 16), Math.floorDiv(pos.getZ(), 16)));
                    return current == null ? Blocks.AIR.defaultBlockState() : current.getBlockState(pos);
                }
                public net.minecraft.world.level.material.FluidState getFluidState(BlockPos pos) {
                    return getBlockState(pos).getFluidState();
                }
            };
            var getter = (LightChunkGetter) Proxy.newProxyInstance(LightChunkGetter.class.getClassLoader(),
                new Class[]{LightChunkGetter.class}, (proxy, method, values) -> {
                    if (method.getName().equals("getLevel")) return worldView;
                    if (method.getName().equals("getChunkForLighting")) {
                        return chunks.get(new ChunkPos((int) values[0], (int) values[1]));
                    }
                    if (method.getName().equals("onLightUpdate")) return null;
                    throw new UnsupportedOperationException(method.toString());
                });
            var engine = new LevelLightEngine(getter, true, sky);
            chunk.setLightEngine(engine);
            engine.updateSectionStatus(SectionPos.of(0, 0, 0), false);
            while (engine.hasLightWork()) engine.runLightUpdates();
            engine.setLightEnabled(new ChunkPos(0, 0), true);
            while (engine.hasLightWork()) engine.runLightUpdates();
            var positions = new ArrayList<ChunkPos>();
            positions.add(new ChunkPos(1, 0));
            if (sky) positions.addAll(List.of(new ChunkPos(2, 0), new ChunkPos(1, -1), new ChunkPos(1, 1)));
            for (var position : positions) {
                engine.updateSectionStatus(SectionPos.of(position.x(), 0, position.z()),
                    chunks.get(position).getSection(0).hasOnlyAir());
                while (engine.hasLightWork()) engine.runLightUpdates();
                engine.setLightEnabled(position, false);
                engine.retainData(position, false);
                while (engine.hasLightWork()) engine.runLightUpdates();
            }
            engine.propagateLightSources(new ChunkPos(1, 0));
            while (engine.hasLightWork()) engine.runLightUpdates();
            out.println("A " + engine.getLayerListener(net.minecraft.world.level.LightLayer.BLOCK).getLightValue(target)
                + " " + engine.getLayerListener(net.minecraft.world.level.LightLayer.SKY).getLightValue(target));
        }
        out.println("END_RESULT");
    }
}
