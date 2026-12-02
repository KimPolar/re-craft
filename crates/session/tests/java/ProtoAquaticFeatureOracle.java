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
import net.minecraft.world.level.block.state.properties.DoubleBlockHalf;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.material.Fluids;

/** Observe water replacement by aquatic plants in protochunks. */
public class ProtoAquaticFeatureOracle {
    static class RecordingLight extends LevelLightEngine {
        int checks;
        int sections;
        RecordingLight() { super(null, false, false); }
        @Override public void checkBlock(BlockPos pos) { checks++; }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { sections++; }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var statePostProcess = BlockBehaviour.BlockStateBase.class.getDeclaredField("postProcess");
        var defaultPostProcess = BlockBehaviour.Properties.class.getDeclaredField("postProcess");
        statePostProcess.setAccessible(true);
        defaultPostProcess.setAccessible(true);
        var defaultRule = defaultPostProcess.get(BlockBehaviour.Properties.of());
        var statuses = List.of(ChunkStatus.TERRAIN, ChunkStatus.FEATURES, ChunkStatus.INITIALIZE_LIGHT);
        var names = List.of("terrain", "features", "initialize_light");
        var plants = new ArrayList<>(List.of(Blocks.SEAGRASS.defaultBlockState(),
            Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.LOWER),
            Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.UPPER),
            Blocks.KELP_PLANT.defaultBlockState()));
        var variants = new ArrayList<>(List.of("seagrass", "lower", "upper", "kelp_plant"));
        for (int age = 0; age <= 25; age++) {
            plants.add(Blocks.KELP.defaultBlockState().setValue(GrowingPlantHeadBlock.AGE, age));
            variants.add("kelp_" + age);
        }
        var lines = new ArrayList<String>();
        for (int i = 0; i < statuses.size(); i++) {
            for (int level = 0; level < 16; level++) {
                for (int plantIndex = 0; plantIndex < plants.size(); plantIndex++) {
                    var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                        LevelHeightAccessor.create(0, 16), factory, null);
                    var position = new BlockPos(1, 7, 1);
                    var water = Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, level);
                    var plant = plants.get(plantIndex);
                    chunk.setBlockState(position, water, 2);
                    var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
                    chunk.setLightEngine(light);
                    chunk.setPersistedStatus(statuses.get(i));
                    if (chunk.setBlockState(position, plant, 2) != water
                            || chunk.getBlockState(position) != plant) {
                        throw new AssertionError("unexpected aquatic plant transition");
                    }
                    var fluid = plant.getFluidState();
                    var rule = statePostProcess.get(plant);
                    var defaultPost = rule.getClass() == defaultRule.getClass()
                        && rule.getClass().getDeclaredFields().length == 0;
                    if (water.useShapeForLightOcclusion() || plant.useShapeForLightOcclusion()
                            || plant.hasBlockEntity() || !defaultPost
                            || plant.getPostProcessPos(chunk, position) != null
                            || fluid.getType() != Fluids.WATER || !fluid.isSource() || fluid.getAmount() != 8
                            || light.checks != 0 || light.sections != 0) {
                        throw new AssertionError("unexpected aquatic plant effect or light callback");
                    }
                    lines.add(names.get(i) + " " + level + " " + variants.get(plantIndex)
                        + " " + light.checks + " " + light.sections
                        + " " + BuiltInRegistries.FLUID.getKey(fluid.getType())
                        + " " + fluid.isSource() + " " + fluid.getAmount());
                }
            }
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
