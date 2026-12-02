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
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;

/** Observe dry glow lichen writes and light sources in protochunk sections. */
public class ProtoLichenFeatureOracle {
    static final List<Direction> DIRECTIONS = List.of(Direction.DOWN, Direction.UP, Direction.NORTH,
        Direction.SOUTH, Direction.WEST, Direction.EAST);

    static BlockState lichen(int mask) {
        var state = Blocks.GLOW_LICHEN.defaultBlockState()
            .setValue(BlockStateProperties.WATERLOGGED, false);
        for (int face = 0; face < DIRECTIONS.size(); face++) {
            state = state.setValue(MultifaceBlock.getFaceProperty(DIRECTIONS.get(face)),
                (mask & (1 << face)) != 0);
        }
        return state;
    }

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
            for (var before : List.of(Blocks.AIR.defaultBlockState(), Blocks.CAVE_AIR.defaultBlockState())) {
                for (boolean anchor : new boolean[] {false, true}) {
                    for (int mask = 0; mask < 64; mask++) {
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
                        var lichen = lichen(mask);
                        var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
                        chunk.setLightEngine(light);
                        chunk.setPersistedStatus(statuses.get(i));
                        if (chunk.setBlockState(position, lichen, 2) != before
                                || chunk.getBlockState(position) != lichen) {
                            throw new AssertionError("unexpected lichen transition");
                        }
                        var initialized = statuses.get(i).isOrAfter(ChunkStatus.INITIALIZE_LIGHT);
                        var rule = statePostProcess.get(lichen);
                        var defaultPost = rule.getClass() == defaultRule.getClass()
                            && rule.getClass().getDeclaredFields().length == 0;
                        var sources = new ArrayList<BlockPos>();
                        chunk.findBlockLightSources((p, state) -> sources.add(p.immutable()));
                        if (lichen.hasBlockEntity() || !lichen.getFluidState().isEmpty()
                                || !defaultPost || lichen.getPostProcessPos(chunk, position) != null
                                || lichen.useShapeForLightOcclusion()
                                || lichen.getLightEmission() != (mask == 0 ? 0 : 7)
                                || !sources.equals(mask == 0 ? List.of() : List.of(position))
                                || light.checks != (initialized && mask != 0 ? 1 : 0)
                                || light.sections != (initialized && !anchor ? 1 : 0)) {
                            throw new AssertionError("unexpected lichen side effect or light callback");
                        }
                        lines.add(names.get(i) + " " + BuiltInRegistries.BLOCK.getKey(before.getBlock())
                            + " " + anchor + " " + mask + " "
                            + BuiltInRegistries.BLOCK.getKey(visible.getBlock()) + " "
                            + BuiltInRegistries.BLOCK.getKey(stored.getBlock()) + " "
                            + lichen.getLightEmission() + " " + light.checks + " " + light.sections);
                    }
                }
            }
            for (int previous = 1; previous < 64; previous++) {
                for (int face = 0; face < DIRECTIONS.size(); face++) {
                    if ((previous & (1 << face)) != 0) continue;
                    var next = previous | (1 << face);
                    var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                        LevelHeightAccessor.create(0, 16), factory, null);
                    var position = new BlockPos(1, 7, 1);
                    var old = lichen(previous);
                    var replacement = lichen(next);
                    chunk.setBlockState(position, old, 2);
                    var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
                    chunk.setLightEngine(light);
                    chunk.setPersistedStatus(statuses.get(i));
                    if (chunk.setBlockState(position, replacement, 2) != old
                            || chunk.getBlockState(position) != replacement
                            || light.checks != 0 || light.sections != 0) {
                        throw new AssertionError("unexpected lichen face-addition callback");
                    }
                    lines.add(names.get(i) + " add " + previous + " " + next
                        + " " + light.checks + " " + light.sections);
                }
            }
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
