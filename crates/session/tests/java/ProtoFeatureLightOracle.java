import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockBehaviour;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.material.Fluids;

/** Observe ProtoChunk's light callbacks around the INITIALIZE_LIGHT boundary. */
public class ProtoFeatureLightOracle {
    static PalettedContainerFactory factory;
    static sun.misc.Unsafe unsafe;

    static class RecordingLight extends LevelLightEngine {
        int checks;
        int sections;
        RecordingLight() { super(null, false, false); }
        @Override public void checkBlock(BlockPos pos) { checks++; }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { sections++; }
    }

    static String probe(String stage, ChunkStatus status, String name, BlockState before, BlockState after)
            throws InstantiationException {
        return probe(stage, status, name, before, after, false);
    }

    static String probe(String stage, ChunkStatus status, String name, BlockState before, BlockState after,
            boolean keepNonempty) throws InstantiationException {
        var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        var position = new BlockPos(1, 7, 1);
        chunk.setBlockState(position, before, 2);
        if (keepNonempty) chunk.setBlockState(new BlockPos(2, 7, 1), Blocks.STONE.defaultBlockState(), 2);
        var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
        chunk.setLightEngine(light);
        chunk.setPersistedStatus(status);
        var old = chunk.setBlockState(position, after, 2);
        var visible = chunk.getBlockState(position);
        if (old != before || ((!after.is(Blocks.CAVE_AIR) || keepNonempty) && visible != after)) {
            throw new AssertionError("block transition differs");
        }
        if (after.is(Blocks.SULFUR) && (before.hasBlockEntity() || after.hasBlockEntity()
                || after.getPostProcessPos(chunk, position) != null)) {
            throw new AssertionError("unexpected sulfur block side effect");
        }
        if (after.is(Blocks.SPAWNER) && (before.hasBlockEntity() || !after.hasBlockEntity()
                || after.getPostProcessPos(chunk, position) != null)) {
            throw new AssertionError("unexpected spawner block side effect");
        }
        if (after.is(Blocks.END_GATEWAY)) {
            var sources = new ArrayList<BlockPos>();
            chunk.findBlockLightSources((p, state) -> {
                if (state == after) sources.add(p.immutable());
            });
            if (before.hasBlockEntity() || !after.hasBlockEntity() || after.getLightEmission() != 15
                    || after.getPostProcessPos(chunk, position) != null || !sources.equals(List.of(position))) {
                throw new AssertionError("unexpected gateway block side effect or source");
            }
        }
        if (after.is(Blocks.COBWEB) && (before.hasBlockEntity() || after.hasBlockEntity()
                || after.getPostProcessPos(chunk, position) != null)) {
            throw new AssertionError("unexpected cobweb block side effect");
        }
        if (after.is(Blocks.LAVA)) {
            var fluid = after.getFluidState();
            var sources = new ArrayList<BlockPos>();
            chunk.findBlockLightSources((p, state) -> {
                if (state == after) sources.add(p.immutable());
            });
            if (before.hasBlockEntity() || after.hasBlockEntity()
                    || after.getPostProcessPos(chunk, position) != null
                    || fluid.getType() != Fluids.LAVA || !fluid.isSource()
                    || after.getLightEmission() != 15 || !sources.equals(List.of(position))) {
                throw new AssertionError("unexpected lava block side effect or source");
            }
        }
        var result = stage + " " + name + " " + light.checks + " " + light.sections;
        if (after.is(Blocks.CAVE_AIR)) {
            var stored = chunk.getSection(0).getBlockState(1, 7, 1);
            result += " " + BuiltInRegistries.BLOCK.getKey(visible.getBlock())
                + " " + BuiltInRegistries.BLOCK.getKey(stored.getBlock());
        }
        return result;
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);

        var sulfur = Blocks.SULFUR.defaultBlockState();
        var statePostProcess = BlockBehaviour.BlockStateBase.class.getDeclaredField("postProcess");
        var defaultPostProcess = BlockBehaviour.Properties.class.getDeclaredField("postProcess");
        statePostProcess.setAccessible(true);
        defaultPostProcess.setAccessible(true);
        var sulfurRule = statePostProcess.get(sulfur);
        var defaultRule = defaultPostProcess.get(BlockBehaviour.Properties.of());
        if (sulfurRule.getClass() != defaultRule.getClass()
                || sulfurRule.getClass().getDeclaredFields().length != 0) {
            throw new AssertionError("sulfur has a non-default postprocess rule");
        }
        var water = Blocks.WATER.defaultBlockState();
        var lava = Blocks.LAVA.defaultBlockState();
        var lavaRule = statePostProcess.get(lava);
        if (lavaRule.getClass() != defaultRule.getClass()
                || lavaRule.getClass().getDeclaredFields().length != 0) {
            throw new AssertionError("lava has a non-default postprocess rule");
        }
        var stone = Blocks.STONE.defaultBlockState();
        var deepslate = Blocks.DEEPSLATE.defaultBlockState();
        if (deepslate.getValue(RotatedPillarBlock.AXIS) != Direction.Axis.Y) {
            throw new AssertionError("unexpected default deepslate axis");
        }
        var cinnabar = Blocks.CINNABAR.defaultBlockState();
        if (!cinnabar.getProperties().isEmpty()) {
            throw new AssertionError("unexpected cinnabar properties");
        }
        var air = Blocks.AIR.defaultBlockState();
        var caveAir = Blocks.CAVE_AIR.defaultBlockState();
        var spawner = Blocks.SPAWNER.defaultBlockState();
        var cobweb = Blocks.COBWEB.defaultBlockState();
        var lines = new ArrayList<String>();
        var statuses = List.of(ChunkStatus.TERRAIN, ChunkStatus.FEATURES, ChunkStatus.INITIALIZE_LIGHT);
        var names = List.of("terrain", "features", "initialize_light");
        for (int i = 0; i < statuses.size(); i++) {
            var status = statuses.get(i);
            var name = names.get(i);
            lines.add(probe(name, status, "sulfur_water", sulfur, water));
            lines.add(probe(name, status, "stone_water", stone, water));
            lines.add(probe(name, status, "sulfur_stone", sulfur, stone));
            lines.add(probe(name, status, "air_stone", air, stone));
            lines.add(probe(name, status, "air_bedrock", air, Blocks.BEDROCK.defaultBlockState()));
            lines.add(probe(name, status, "air_bedrock_nonempty", air, Blocks.BEDROCK.defaultBlockState(), true));
            lines.add(probe(name, status, "air_gateway", air, Blocks.END_GATEWAY.defaultBlockState()));
            lines.add(probe(name, status, "air_gateway_nonempty", air, Blocks.END_GATEWAY.defaultBlockState(), true));
            lines.add(probe(name, status, "air_spawner", air, spawner));
            lines.add(probe(name, status, "air_spawner_nonempty", air, spawner, true));
            lines.add(probe(name, status, "cave_air_spawner_nonempty", caveAir, spawner, true));
            lines.add(probe(name, status, "air_cobweb", air, cobweb));
            lines.add(probe(name, status, "cave_air_cobweb_nonempty", caveAir, cobweb, true));
            lines.add(probe(name, status, "cobweb_spawner_nonempty", cobweb, spawner, true));
            lines.add(probe(name, status, "sulfur_cave_air", sulfur, caveAir));
            lines.add(probe(name, status, "stone_cave_air", stone, caveAir));
            lines.add(probe(name, status, "sulfur_cave_air_nonempty", sulfur, caveAir, true));
            lines.add(probe(name, status, "stone_cave_air_nonempty", stone, caveAir, true));
            lines.add(probe(name, status, "deepslate_water", deepslate, water));
            lines.add(probe(name, status, "deepslate_cave_air", deepslate, caveAir));
            lines.add(probe(name, status, "deepslate_cave_air_nonempty", deepslate, caveAir, true));
            lines.add(probe(name, status, "air_cave_air", air, caveAir));
            lines.add(probe(name, status, "air_cave_air_nonempty", air, caveAir, true));
            lines.add(probe(name, status, "cinnabar_water", cinnabar, water));
            lines.add(probe(name, status, "cinnabar_cave_air", cinnabar, caveAir));
            lines.add(probe(name, status, "cinnabar_cave_air_nonempty", cinnabar, caveAir, true));
            lines.add(probe(name, status, "deepslate_sulfur", deepslate, sulfur));
            lines.add(probe(name, status, "stone_sulfur", stone, sulfur));
            lines.add(probe(name, status, "cinnabar_sulfur", cinnabar, sulfur));
            lines.add(probe(name, status, "sulfur_lava", sulfur, lava));
            lines.add(probe(name, status, "stone_lava", stone, lava));
            lines.add(probe(name, status, "deepslate_lava", deepslate, lava));
            lines.add(probe(name, status, "cinnabar_lava", cinnabar, lava));
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
