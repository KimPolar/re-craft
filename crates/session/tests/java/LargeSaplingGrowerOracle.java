import com.mojang.serialization.Lifecycle;
import com.mojang.serialization.MapCodec;
import java.util.*;
import java.util.function.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.worldgen.features.TreeFeatures;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.SaplingBlock;
import net.minecraft.world.level.block.grower.TreeGrower;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.blockscan.BlockMatcher;
import net.minecraft.world.level.blockscan.BlockStateConsumer;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.feature.Feature;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;

/** Observe TreeGrower up to the first attempted tree write. */
public class LargeSaplingGrowerOracle {
    private static final class TreeRequested extends RuntimeException {}
    private static Feature sentinel() {
        return new Feature() {
            public MapCodec<? extends Feature> codec() { throw new AssertionError(); }
            public boolean place(WorldGenLevel w, ChunkGenerator g, RandomSource r, BlockPos p) {
                throw new AssertionError("sapling removal should be observed first");
            }
        };
    }
    private static RegistryAccess access;

    private static final class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public RegistryAccess registryAccess() { return access; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return Fluids.EMPTY.defaultFluidState(); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            if (!state.is(Blocks.AIR) || flags != 818) throw new AssertionError("unexpected write");
            throw new TreeRequested();
        }
        @Override public BlockMatcher findBlocksIn(BlockPos min, BlockPos max) {
            return new BlockMatcher(this) {
                protected boolean anyMatched(Predicate<BlockState> predicate) {
                    for (var pos : BlockPos.betweenClosed(min, max)) {
                        if (predicate.test(getBlockState(pos))) return true;
                    }
                    return false;
                }
                public boolean atLeastMatched(int count) { throw new AssertionError(); }
                public void forEach(BiConsumer<BlockPos, BlockState> consumer) { throw new AssertionError(); }
                public boolean forEachUntil(BlockStateConsumer consumer) { throw new AssertionError(); }
            };
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var registry = new MappedRegistry<Feature>(Registries.FEATURE, Lifecycle.stable());
        registry.register(TreeFeatures.DARK_OAK, sentinel(), RegistrationInfo.BUILT_IN);
        registry.register(TreeFeatures.PALE_OAK_BONEMEAL, sentinel(), RegistrationInfo.BUILT_IN);
        access = new RegistryAccess.ImmutableRegistryAccess(List.of(registry.freeze()));
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(Blocks.DANDELION.builtInRegistryHolder(), List.of(BlockTags.FLOWERS));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        for (int species = 0; species < 2; species++) {
            var block = species == 0 ? Blocks.DARK_OAK_SAPLING : Blocks.PALE_OAK_SAPLING;
            var grower = species == 0 ? TreeGrower.DARK_OAK : TreeGrower.PALE_OAK;
            for (int mask = 0; mask < 256; mask++) {
                for (int flower = 0; flower < 2; flower++) {
                    for (long seed : new long[] {0, 1, -1, 987654321}) {
                        world.blocks = new HashMap<>();
                        var source = block.defaultBlockState().setValue(SaplingBlock.STAGE, 1);
                        world.blocks.put(BlockPos.ZERO, source);
                        int bit = 0;
                        for (int x = -1; x <= 1; x++) for (int z = -1; z <= 1; z++) {
                            if (x == 0 && z == 0) continue;
                            if ((mask & (1 << bit)) != 0) {
                                world.blocks.put(new BlockPos(x, 0, z),
                                    block.defaultBlockState().setValue(SaplingBlock.STAGE, bit & 1));
                            }
                            bit++;
                        }
                        if (flower != 0) world.blocks.put(new BlockPos(2, 1, 2), Blocks.DANDELION.defaultBlockState());
                        var random = RandomSource.create(seed);
                        boolean tree = false;
                        try {
                            if (grower.growTree(world, null, BlockPos.ZERO, source, random))
                                throw new AssertionError("unexpected successful tree");
                        } catch (TreeRequested expected) {
                            tree = true;
                        }
                        System.out.printf("M %d %d %d %d %s %d%n", species, mask, flower, seed,
                            tree, random.nextInt());
                    }
                }
            }
        }
    }
}
