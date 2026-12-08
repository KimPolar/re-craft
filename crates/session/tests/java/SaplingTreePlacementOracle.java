import java.lang.reflect.Proxy;
import java.util.*;
import java.util.function.BiConsumer;
import java.util.function.Predicate;
import com.mojang.serialization.Lifecycle;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.data.worldgen.features.TreeFeatures;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.ScheduledTickAccess;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LeavesBlock;
import net.minecraft.world.level.block.SaplingBlock;
import net.minecraft.world.level.block.grower.TreeGrower;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.blockscan.BlockMatcher;
import net.minecraft.world.level.blockscan.BlockStateConsumer;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.levelgen.feature.Feature;

/** Run the actual 26.3 tree feature with a deterministic live-level stream. */
public class SaplingTreePlacementOracle {
    static final int OX = 16_000_000, OZ = -16_000_000;
    static String pos(BlockPos p) { return (p.getX()-OX)+","+p.getY()+","+(p.getZ()-OZ); }
    static String state(BlockState state) {
        var properties = new TreeMap<String,String>();
        state.getValues().forEach(value -> properties.put(value.property().getName(), value.valueName()));
        var values = new ArrayList<String>();
        properties.forEach((key, value) -> values.add(key+"="+value));
        return BuiltInRegistries.BLOCK.getKey(state.getBlock()) + "[" + String.join("|", values) + "]";
    }
    static final class FailedWorld extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        List<String> operations;
        RegistryAccess access;
        RandomSource random;
        ScheduledTickAccess leafTicks;
        FailedWorld() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public RegistryAccess registryAccess() { return access; }
        @Override public int getMinY() { return 0; }
        @Override public int getMaxY() { return 31; }
        @Override public RandomSource getRandom() { return random; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return Fluids.EMPTY.defaultFluidState(); }
        @Override public boolean isStateAtPosition(BlockPos pos, Predicate<BlockState> predicate) {
            return predicate.test(getBlockState(pos));
        }
        @Override public boolean isFluidAtPosition(BlockPos pos, Predicate<FluidState> predicate) {
            return predicate.test(getFluidState(pos));
        }
        @Override public boolean setBlock(BlockPos pos, BlockState next, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == next) return false;
            blocks.put(pos.immutable(), next);
            operations.add("W," + pos(pos) + "," + flags + "," + state(next));
            if (flags == 260) {
                for (var direction : List.of(Direction.WEST, Direction.EAST, Direction.NORTH,
                        Direction.SOUTH, Direction.DOWN, Direction.UP)) {
                    var neighborPos = pos.relative(direction);
                    var neighbor = getBlockState(neighborPos);
                    if (neighbor.is(Blocks.DARK_OAK_SAPLING)) {
                        var updated = neighbor.updateShape(this, this, neighborPos,
                                direction.getOpposite(), pos, next, random);
                        if (updated != neighbor) throw new AssertionError("unsupported sibling effect");
                    } else if (neighbor.is(Blocks.OAK_LEAVES)) {
                        var updated = neighbor.updateShape(this, leafTicks, neighborPos,
                                direction.getOpposite(), pos, next, random);
                        if (updated != neighbor) throw new AssertionError("unexpected leaf change");
                    }
                }
            }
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
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        for (var block : List.of(Blocks.OAK_LOG, Blocks.BIRCH_LOG, Blocks.DARK_OAK_LOG))
            bind.invoke(block.builtInRegistryHolder(), List.of(BlockTags.LOGS, BlockTags.PREVENTS_NEARBY_LEAF_DECAY));
        for (var block : List.of(Blocks.OAK_LEAVES, Blocks.BIRCH_LEAVES, Blocks.DARK_OAK_LEAVES))
            bind.invoke(block.builtInRegistryHolder(), List.of(BlockTags.REPLACEABLE_BY_TREES, BlockTags.LEAVES));
        // Real vanilla dirt is protected by the soil-beneath-tree provider.
        // Omitting this tag would incorrectly add dirt to the trunk set and
        // change the order of subsequent leaf-distance updates.
        bind.invoke(Blocks.DIRT.builtInRegistryHolder(), List.of(BlockTags.DIRT,
                BlockTags.CANNOT_REPLACE_BELOW_TREE_TRUNK, BlockTags.SUPPORTS_VEGETATION));
        var lookup = VanillaRegistries.createWorldLookup().lookupOrThrow(Registries.FEATURE);
        var keys = List.of(TreeFeatures.OAK, TreeFeatures.FANCY_OAK, TreeFeatures.BIRCH, TreeFeatures.DARK_OAK);
        var saplings = List.of(Blocks.OAK_SAPLING, Blocks.OAK_SAPLING, Blocks.BIRCH_SAPLING, Blocks.DARK_OAK_SAPLING);
        for (int type=0; type<keys.size(); type++) for (long seed : new long[]{0,1,-1,42,987654321}) {
            Feature feature = lookup.getOrThrow(keys.get(type)).value();
            var blocks = new HashMap<BlockPos,BlockState>();
            var operations = new ArrayList<String>();
            for (int x=7; x<=9; x++) for (int z=7; z<=9; z++)
                blocks.put(new BlockPos(OX+x,7,OZ+z), Blocks.DIRT.defaultBlockState());
            var source = saplings.get(type).defaultBlockState().setValue(SaplingBlock.STAGE, 1);
            var origin = new BlockPos(OX+8,8,OZ+8);
            for (int x=0; x<=(type==3?1:0); x++) for (int z=0; z<=(type==3?1:0); z++)
                blocks.put(origin.offset(x,0,z), source);
            var random = RandomSource.create(seed);
            var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class[]{WorldGenLevel.class}, (proxy, method, value) -> {
                    String name=method.getName();
                    if (name.equals("getMinY")) return 0;
                    if (name.equals("getMaxY")) return 31;
                    if (name.equals("getRandom")) return random;
                    if (name.equals("getBlockState") || name.equals("isStateAtPosition")) {
                        var p=(BlockPos)value[0];
                        var s=blocks.getOrDefault(p,(p.getY()<0 || p.getY()>31 ? Blocks.VOID_AIR : Blocks.AIR).defaultBlockState());
                        return name.equals("getBlockState") ? s : ((Predicate<BlockState>)value[1]).test(s);
                    }
                    if (name.equals("isFluidAtPosition")) return ((Predicate<FluidState>)value[1]).test(Fluids.EMPTY.defaultFluidState());
                    if (name.equals("setBlock")) {
                        var p=((BlockPos)value[0]).immutable(); var next=(BlockState)value[1]; int flags=(int)value[2];
                        var old=blocks.getOrDefault(p,Blocks.AIR.defaultBlockState());
                        if (old==next) return false;
                        blocks.put(p,next); operations.add("W,"+pos(p)+","+flags+","+state(next)); return true;
                    }
                    if (name.equals("scheduleTick")) {
                        if (!(value[1] instanceof Block b)) throw new AssertionError("unexpected fluid tick");
                        operations.add("T,"+pos((BlockPos)value[0])+","+BuiltInRegistries.BLOCK.getKey(b)+","+value[2]);
                        return null;
                    }
                    throw new UnsupportedOperationException(method.toString());
                });
            if (type==3) {
                for (var delta : List.of(new int[]{0,0},new int[]{1,0},new int[]{0,1},new int[]{1,1}))
                    world.setBlock(origin.offset(delta[0],0,delta[1]), Blocks.AIR.defaultBlockState(), 818);
            } else world.setBlock(origin, Blocks.AIR.defaultBlockState(), 818);
            boolean placed=feature.place(world,null,random,origin);
            out.printf("C %d %d %s %d %s%n", type, seed, placed, random.nextInt(), String.join(";",operations));
        }

        var features = new MappedRegistry<Feature>(Registries.FEATURE, Lifecycle.stable());
        for (var key : List.of(TreeFeatures.OAK, TreeFeatures.FANCY_OAK, TreeFeatures.BIRCH, TreeFeatures.DARK_OAK))
            features.register(key, lookup.getOrThrow(key).value(), net.minecraft.core.RegistrationInfo.BUILT_IN);
        var access = new RegistryAccess.ImmutableRegistryAccess(List.of(features.freeze()));
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var world = (FailedWorld)((sun.misc.Unsafe)unsafeField.get(null)).allocateInstance(FailedWorld.class);
        var growers = List.of(TreeGrower.OAK, TreeGrower.BIRCH);
        var smallSaplings = List.of(Blocks.OAK_SAPLING, Blocks.BIRCH_SAPLING);
        for (int type=0; type<growers.size(); type++) for (int stage=0; stage<2; stage++)
            for (long seed : new long[]{0,1,-1,42,987654321}) {
                world.blocks = new HashMap<>();
                world.operations = new ArrayList<>();
                world.access = access;
                var origin = new BlockPos(OX+8,8,OZ+8);
                var source = smallSaplings.get(type).defaultBlockState().setValue(SaplingBlock.STAGE, stage);
                world.blocks.put(origin, source);
                for (int x=7; x<=9; x++) for (int z=7; z<=9; z++)
                    world.blocks.put(new BlockPos(OX+x,7,OZ+z), Blocks.DIRT.defaultBlockState());
                world.blocks.put(origin.above(2), Blocks.STONE.defaultBlockState());
                var random = RandomSource.create(seed);
                world.random = random;
                boolean placed = growers.get(type).growTree(world, null, origin, source, random);
                if (placed || world.getBlockState(origin) != source) throw new AssertionError("sapling was not restored");
                out.printf("F %d %d %d %s %d %s%n", type, stage, seed, placed, random.nextInt(), String.join(";", world.operations));
            }

        var offsets = List.of(new int[]{0,0}, new int[]{1,0}, new int[]{0,1}, new int[]{1,1});
        for (int stage=0; stage<2; stage++) for (int corner=0; corner<4; corner++)
            for (long seed : new long[]{0,1,-1,42,987654321}) {
                world.blocks = new HashMap<>();
                world.operations = new ArrayList<>();
                world.access = access;
                var origin = new BlockPos(OX+8,8,OZ+8);
                for (int x=7; x<=10; x++) for (int z=7; z<=10; z++)
                    world.blocks.put(new BlockPos(OX+x,7,OZ+z), Blocks.DIRT.defaultBlockState());
                var originals = new HashMap<BlockPos, BlockState>();
                for (int i=0; i<offsets.size(); i++) {
                    var delta=offsets.get(i); var pos=origin.offset(delta[0],0,delta[1]);
                    var source=Blocks.DARK_OAK_SAPLING.defaultBlockState().setValue(SaplingBlock.STAGE, (stage+i)%2);
                    world.blocks.put(pos, source); originals.put(pos, source);
                }
                var delta=offsets.get(corner); var trigger=origin.offset(delta[0],0,delta[1]);
                world.blocks.put(origin.above(2), Blocks.STONE.defaultBlockState());
                var random=RandomSource.create(seed); world.random=random;
                boolean placed=TreeGrower.DARK_OAK.growTree(world,null,trigger,world.getBlockState(trigger),random);
                if (placed) throw new AssertionError("large tree unexpectedly grew");
                for (var entry : originals.entrySet())
                    if (world.getBlockState(entry.getKey()) != entry.getValue()) throw new AssertionError("large sapling was not restored");
                out.printf("L %d %d %d %s %d %s%n", stage, corner, seed, placed, random.nextInt(), String.join(";",world.operations));
            }

        var ticks = (ScheduledTickAccess) Proxy.newProxyInstance(ScheduledTickAccess.class.getClassLoader(),
                new Class[]{ScheduledTickAccess.class}, (proxy, method, arguments) -> { throw new AssertionError("unexpected tick"); });
        for (boolean supported : new boolean[]{false,true}) {
            var tags = new ArrayList<>(List.of(BlockTags.DIRT, BlockTags.CANNOT_REPLACE_BELOW_TREE_TRUNK));
            if (supported) tags.add(BlockTags.SUPPORTS_VEGETATION);
            bind.invoke(Blocks.DIRT.builtInRegistryHolder(), tags);
            for (int stage=0; stage<2; stage++) for (var direction : Direction.values()) {
                world.blocks = new HashMap<>();
                var changed = new BlockPos(OX+8,8,OZ+8); var neighbor = changed.relative(direction);
                world.blocks.put(neighbor.below(), Blocks.DIRT.defaultBlockState());
                var sapling = Blocks.DARK_OAK_SAPLING.defaultBlockState().setValue(SaplingBlock.STAGE, stage);
                var random = RandomSource.create(42);
                var updated = sapling.updateShape(world, ticks, neighbor, direction.getOpposite(), changed, sapling, random);
                out.printf("S %s %d %s %s %d%n", supported, stage, direction, updated == sapling, random.nextInt());
            }
        }

        for (boolean tagged : new boolean[]{false,true}) {
            bind.invoke(Blocks.OAK_SAPLING.builtInRegistryHolder(),
                    tagged ? List.of(BlockTags.PREVENTS_NEARBY_LEAF_DECAY) : List.of());
            for (int distance=1; distance<=7; distance++) for (boolean persistent : new boolean[]{false,true})
                for (var direction : Direction.values()) {
                    world.blocks = new HashMap<>();
                    world.operations = new ArrayList<>();
                    world.access = access;
                    var origin = new BlockPos(OX+8,8,OZ+8);
                    for (int x=7; x<=9; x++) for (int z=7; z<=9; z++)
                        world.blocks.put(new BlockPos(OX+x,7,OZ+z), Blocks.DIRT.defaultBlockState());
                    var source = Blocks.OAK_SAPLING.defaultBlockState().setValue(SaplingBlock.STAGE,1);
                    var leaf = Blocks.OAK_LEAVES.defaultBlockState().setValue(LeavesBlock.DISTANCE,distance)
                            .setValue(LeavesBlock.PERSISTENT,persistent).setValue(LeavesBlock.WATERLOGGED,false);
                    world.blocks.put(origin,source);
                    world.blocks.put(origin.relative(direction),leaf);
                    world.blocks.put(origin.above(2),Blocks.STONE.defaultBlockState());
                    world.leafTicks = (ScheduledTickAccess) Proxy.newProxyInstance(ScheduledTickAccess.class.getClassLoader(),
                            new Class[]{ScheduledTickAccess.class}, (proxy, method, arguments) -> {
                                if (!method.getName().equals("scheduleTick") || !(arguments[1] instanceof Block block))
                                    throw new AssertionError("unexpected leaf tick: " + method);
                                world.operations.add("T,"+pos((BlockPos)arguments[0])+","+BuiltInRegistries.BLOCK.getKey(block)+","+arguments[2]);
                                return null;
                            });
                    var random=RandomSource.create(42); world.random=random;
                    boolean placed=TreeGrower.OAK.growTree(world,null,origin,source,random);
                    if (placed || world.getBlockState(origin) != source) throw new AssertionError("leaf test sapling was not restored");
                    out.printf("V %s %d %s %s %s %d %s%n", tagged,distance,persistent,direction,placed,random.nextInt(),String.join(";",world.operations));
                }
        }

        bind.invoke(Blocks.OAK_SAPLING.builtInRegistryHolder(), List.of());
        world.blocks = new HashMap<>();
        world.operations = new ArrayList<>();
        world.access = access;
        var origin = new BlockPos(OX+8,8,OZ+8);
        for (int x=7; x<=9; x++) for (int z=7; z<=9; z++)
            world.blocks.put(new BlockPos(OX+x,7,OZ+z), Blocks.DIRT.defaultBlockState());
        var source = Blocks.OAK_SAPLING.defaultBlockState().setValue(SaplingBlock.STAGE,1);
        var leaf = Blocks.OAK_LEAVES.defaultBlockState().setValue(LeavesBlock.DISTANCE,7)
                .setValue(LeavesBlock.PERSISTENT,false).setValue(LeavesBlock.WATERLOGGED,false);
        world.blocks.put(origin,source);
        for (var direction : List.of(Direction.WEST,Direction.EAST,Direction.NORTH,Direction.SOUTH))
            world.blocks.put(origin.relative(direction),leaf);
        world.blocks.put(origin.above(2),Blocks.STONE.defaultBlockState());
        world.leafTicks = (ScheduledTickAccess) Proxy.newProxyInstance(ScheduledTickAccess.class.getClassLoader(),
                new Class[]{ScheduledTickAccess.class}, (proxy, method, arguments) -> {
                    if (!method.getName().equals("scheduleTick") || !(arguments[1] instanceof Block block))
                        throw new AssertionError("unexpected leaf tick: " + method);
                    world.operations.add("T,"+pos((BlockPos)arguments[0])+","+BuiltInRegistries.BLOCK.getKey(block)+","+arguments[2]);
                    return null;
                });
        var random=RandomSource.create(42); world.random=random;
        boolean placed=TreeGrower.OAK.growTree(world,null,origin,source,random);
        if (placed || world.getBlockState(origin) != source) throw new AssertionError("multi-leaf sapling was not restored");
        out.printf("M %s %d %s%n",placed,random.nextInt(),String.join(";",world.operations));
    }
}
