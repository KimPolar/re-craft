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
import net.minecraft.world.level.block.state.properties.SpeleothemThickness;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.material.Fluids;

/** Observe water-to-sulfur-spike writes before and after light initialization. */
public class ProtoSpikeFeatureOracle {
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
        var lines = new ArrayList<String>();
        for (int i = 0; i < statuses.size(); i++) {
            for (int waterLevel = 0; waterLevel < 16; waterLevel++) {
                for (var direction : List.of(Direction.UP, Direction.DOWN)) {
                    for (var thickness : SpeleothemThickness.values()) {
                        for (boolean wet : new boolean[] {false, true}) {
                            var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                                LevelHeightAccessor.create(0, 16), factory, null);
                            var position = new BlockPos(1, 7, 1);
                            var water = Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, waterLevel);
                            var spike = Blocks.SULFUR_SPIKE.defaultBlockState()
                                .setValue(SpeleothemBlock.TIP_DIRECTION, direction)
                                .setValue(SpeleothemBlock.THICKNESS, thickness)
                                .setValue(SpeleothemBlock.WATERLOGGED, wet);
                            chunk.setBlockState(position, water, 2);
                            var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
                            chunk.setLightEngine(light);
                            chunk.setPersistedStatus(statuses.get(i));
                            if (chunk.setBlockState(position, spike, 2) != water
                                    || chunk.getBlockState(position) != spike) {
                                throw new AssertionError("spike transition differs");
                            }
                            var fluid = spike.getFluidState();
                            var rule = statePostProcess.get(spike);
                            var defaultPost = rule.getClass() == defaultRule.getClass()
                                && rule.getClass().getDeclaredFields().length == 0;
                            if (water.useShapeForLightOcclusion() || spike.useShapeForLightOcclusion()) {
                                throw new AssertionError("unexpected light occlusion shape");
                            }
                            if (spike.hasBlockEntity() || !defaultPost
                                    || spike.getPostProcessPos(chunk, position) != null) {
                                throw new AssertionError("unexpected spike block side effect");
                            }
                            if (wet ? fluid.getType() != Fluids.WATER || !fluid.isSource() || fluid.getAmount() != 8
                                    : !fluid.isEmpty()) {
                                throw new AssertionError("unexpected spike fluid state");
                            }
                            var expectedChecks = statuses.get(i).isOrAfter(ChunkStatus.INITIALIZE_LIGHT) && !wet ? 1 : 0;
                            if (light.checks != expectedChecks || light.sections != 0) {
                                throw new AssertionError("unexpected spike light callbacks");
                            }
                            lines.add(names.get(i) + " " + waterLevel + " " + direction.getName()
                                + " " + thickness.getSerializedName() + " " + wet
                                + " " + light.checks + " " + light.sections
                                + " " + spike.hasBlockEntity() + " " + defaultPost
                                + " " + (spike.getPostProcessPos(chunk, position) != null)
                                + " " + BuiltInRegistries.FLUID.getKey(fluid.getType())
                                + " " + fluid.isSource() + " " + fluid.getAmount());
                        }
                    }
                }
            }
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
