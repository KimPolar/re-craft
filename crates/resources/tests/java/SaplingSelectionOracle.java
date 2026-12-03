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
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.grower.TreeGrower;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.blockscan.BlockMatcher;
import net.minecraft.world.level.blockscan.BlockStateConsumer;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.feature.Feature;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;

/** Exercise the actual 26.3 TreeGrower through feature placement. */
public class SaplingSelectionOracle {
    static final String[] FIELDS = {
        "OAK", "FANCY_OAK", "OAK_BEES_005", "FANCY_OAK_BEES_005", "SPRUCE",
        "MEGA_SPRUCE", "MEGA_PINE", "MANGROVE", "TALL_MANGROVE", "AZALEA_TREE",
        "BIRCH", "BIRCH_BEES_005", "JUNGLE_TREE_NO_VINE", "MEGA_JUNGLE_TREE",
        "ACACIA", "CHERRY", "CHERRY_BEES_005", "DARK_OAK", "PALE_OAK_BONEMEAL",
        "RED_POPLAR", "ORANGE_POPLAR", "YELLOW_POPLAR"
    };
    static RegistryAccess[] registries;

    static boolean mega(String id) {
        return id.startsWith("minecraft:mega_") || id.equals("minecraft:dark_oak")
            || id.equals("minecraft:pale_oak_bonemeal");
    }
    static Feature feature(String name) {
        return new Feature() {
            public MapCodec<? extends Feature> codec() { throw new AssertionError(); }
            public boolean place(WorldGenLevel level, ChunkGenerator generator, RandomSource random, BlockPos pos) {
                var world = (World) level;
                world.feature = name;
                world.origin = pos.immutable();
                return true;
            }
        };
    }
    static final class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        List<String> removed;
        RegistryAccess access;
        String feature;
        BlockPos origin;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public RegistryAccess registryAccess() { return access; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return Fluids.EMPTY.defaultFluidState(); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            if (!state.is(Blocks.AIR) || flags != 818 || !blocks.containsKey(pos))
                throw new AssertionError("unexpected sapling removal " + pos + " " + flags);
            removed.add(pos.getX() + "," + pos.getZ());
            blocks.put(pos.immutable(), state);
            return true;
        }
        @Override public BlockMatcher findBlocksIn(BlockPos min, BlockPos max) {
            return new BlockMatcher(this) {
                protected boolean anyMatched(Predicate<BlockState> predicate) {
                    for (var pos : BlockPos.betweenClosed(min, max))
                        if (predicate.test(getBlockState(pos))) return true;
                    return false;
                }
                public boolean atLeastMatched(int count) { throw new AssertionError(); }
                public void forEach(BiConsumer<BlockPos, BlockState> consumer) { throw new AssertionError(); }
                public boolean forEachUntil(BlockStateConsumer consumer) { throw new AssertionError(); }
            };
        }
    }

    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        TreeGrower[] growers = {
            TreeGrower.OAK, TreeGrower.SPRUCE, TreeGrower.MANGROVE, TreeGrower.AZALEA,
            TreeGrower.BIRCH, TreeGrower.JUNGLE, TreeGrower.ACACIA, TreeGrower.CHERRY,
            TreeGrower.DARK_OAK, TreeGrower.PALE_OAK, TreeGrower.POPLAR
        };
        Block[] blocks = {
            Blocks.OAK_SAPLING, Blocks.SPRUCE_SAPLING, Blocks.MANGROVE_PROPAGULE, Blocks.AZALEA,
            Blocks.BIRCH_SAPLING, Blocks.JUNGLE_SAPLING, Blocks.ACACIA_SAPLING, Blocks.CHERRY_SAPLING,
            Blocks.DARK_OAK_SAPLING, Blocks.PALE_OAK_SAPLING, Blocks.POPLAR_SAPLING
        };
        registries = new RegistryAccess[4];
        for (int mode = 0; mode < registries.length; mode++) {
            var registry = new MappedRegistry<Feature>(Registries.FEATURE, Lifecycle.stable());
            for (String field : FIELDS) {
                var key = (net.minecraft.resources.ResourceKey<Feature>) TreeFeatures.class.getField(field).get(null);
                String name = key.identifier().toString();
                if (mode == 0 || (mode == 2 && !mega(name)) || (mode == 3 && mega(name)))
                    registry.register(key, feature(name), RegistrationInfo.BUILT_IN);
            }
            registries[mode] = new RegistryAccess.ImmutableRegistryAccess(List.of(registry.freeze()));
        }
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(Blocks.DANDELION.builtInRegistryHolder(), List.of(BlockTags.FLOWERS));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        for (int species = 0; species < growers.length; species++) {
            for (int flower = 0; flower < 2; flower++) for (int pattern = 0; pattern < 4; pattern++) {
                for (int mode = 0; mode < 4; mode++) for (long seed : new long[] {0, 1, -1, 42, 987654321}) {
                    world.blocks = new HashMap<>();
                    world.removed = new ArrayList<>();
                    world.access = registries[mode];
                    world.feature = null;
                    world.origin = null;
                    var state = blocks[species].defaultBlockState();
                    world.blocks.put(BlockPos.ZERO, state);
                    for (int x = -1; x <= 1; x++) for (int z = -1; z <= 1; z++) {
                        boolean include = pattern == 3 || (pattern == 1 && x >= 0 && z >= 0)
                            || (pattern == 2 && x <= 0 && z <= 0);
                        if (include) world.blocks.put(new BlockPos(x, 0, z), state);
                    }
                    if (flower != 0) world.blocks.put(new BlockPos(2, 1, 2), Blocks.DANDELION.defaultBlockState());
                    var random = RandomSource.create(seed);
                    boolean result = growers[species].growTree(world, null, BlockPos.ZERO, state, random);
                    if (result != (world.feature != null)) throw new AssertionError("unexpected result");
                    String origin = world.origin == null ? "-" : world.origin.getX() + "," + world.origin.getZ();
                    String removed = world.removed.isEmpty() ? "-" : String.join(";", world.removed);
                    System.out.printf("G %d %d %d %d %d %s %s %s %d%n", species, flower, pattern, mode, seed,
                        world.feature == null ? "-" : world.feature, origin, removed, random.nextInt());
                }
            }
        }
    }
}
