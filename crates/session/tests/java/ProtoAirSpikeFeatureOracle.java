import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.properties.SpeleothemThickness;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.material.Fluids;

/** Observe air-to-spike writes in empty and nonempty protochunk sections. */
public class ProtoAirSpikeFeatureOracle {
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
        var statuses = List.of(ChunkStatus.TERRAIN, ChunkStatus.FEATURES, ChunkStatus.INITIALIZE_LIGHT);
        var names = List.of("terrain", "features", "initialize_light");
        var lines = new ArrayList<String>();
        for (int i = 0; i < statuses.size(); i++) {
            for (var before : List.of(Blocks.AIR.defaultBlockState(), Blocks.CAVE_AIR.defaultBlockState())) {
                for (boolean anchor : new boolean[] {false, true}) {
                    for (var direction : List.of(Direction.UP, Direction.DOWN)) {
                        for (var thickness : SpeleothemThickness.values()) {
                            for (boolean wet : new boolean[] {false, true}) {
                                var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                                    LevelHeightAccessor.create(0, 16), factory, null);
                                var position = new BlockPos(1, 7, 1);
                                chunk.setBlockState(position, before, 2);
                                if (anchor) chunk.setBlockState(new BlockPos(2, 7, 1),
                                    Blocks.STONE.defaultBlockState(), 2);
                                var visible = chunk.getBlockState(position);
                                var stored = chunk.getSection(0).getBlockState(1, 7, 1);
                                if (stored != before || visible != (anchor ? before : Blocks.AIR.defaultBlockState())) {
                                    throw new AssertionError("unexpected initial air state");
                                }
                                var spike = Blocks.SULFUR_SPIKE.defaultBlockState()
                                    .setValue(SpeleothemBlock.TIP_DIRECTION, direction)
                                    .setValue(SpeleothemBlock.THICKNESS, thickness)
                                    .setValue(SpeleothemBlock.WATERLOGGED, wet);
                                var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
                                chunk.setLightEngine(light);
                                chunk.setPersistedStatus(statuses.get(i));
                                if (chunk.setBlockState(position, spike, 2) != before
                                        || chunk.getBlockState(position) != spike) {
                                    throw new AssertionError("unexpected spike transition");
                                }
                                var initialized = statuses.get(i).isOrAfter(ChunkStatus.INITIALIZE_LIGHT);
                                if (light.checks != (initialized && wet ? 1 : 0)
                                        || light.sections != (initialized && !anchor ? 1 : 0)) {
                                    throw new AssertionError("unexpected light callbacks");
                                }
                                var fluid = spike.getFluidState();
                                if (spike.hasBlockEntity() || spike.getPostProcessPos(chunk, position) != null
                                        || (wet ? fluid.getType() != Fluids.WATER || !fluid.isSource()
                                            : !fluid.isEmpty())) {
                                    throw new AssertionError("unexpected spike side effect");
                                }
                                lines.add(names.get(i) + " " + BuiltInRegistries.BLOCK.getKey(before.getBlock())
                                    + " " + anchor + " " + direction.getName() + " " + thickness.getSerializedName()
                                    + " " + wet + " " + BuiltInRegistries.BLOCK.getKey(visible.getBlock())
                                    + " " + BuiltInRegistries.BLOCK.getKey(stored.getBlock())
                                    + " " + light.checks + " " + light.sections);
                            }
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
