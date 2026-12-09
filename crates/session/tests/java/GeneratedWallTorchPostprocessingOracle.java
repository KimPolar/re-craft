import java.lang.reflect.Field;
import java.util.*;
import it.unimi.dsi.fastutil.shorts.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.*;
import net.minecraft.world.level.chunk.*;

/** Run Java's real LevelChunk postprocessing over marked wall torches. */
public class GeneratedWallTorchPostprocessingOracle {
    static final Map<BlockPos, BlockState> blocks = new HashMap<>();
    static int writes, flags;

    static void set(Object object, String name, Object value) throws Exception {
        for (Class<?> type = object.getClass(); type != null; type = type.getSuperclass()) {
            try {
                Field field = type.getDeclaredField(name);
                field.setAccessible(true);
                field.set(object, value);
                return;
            } catch (NoSuchFieldException ignored) { }
        }
        throw new NoSuchFieldException(name);
    }

    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.STONE.defaultBlockState());
        }
        @Override public RandomSource getRandom() { return RandomSource.create(42); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int updateFlags, int recursion) {
            writes++;
            flags = updateFlags;
            blocks.put(pos.immutable(), state);
            return true;
        }
    }

    static class FakeChunk extends LevelChunk {
        FakeChunk() { super((Level) null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return new ChunkPos(0, 0); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.STONE.defaultBlockState());
        }
    }

    static class FakeUpgrade extends UpgradeData {
        FakeUpgrade() { super(new CompoundTag(), LevelHeightAccessor.create(0, 16)); }
        @Override public void upgrade(LevelChunk chunk) { }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        var chunk = (FakeChunk) unsafe.allocateInstance(FakeChunk.class);
        set(chunk, "upgradeData", unsafe.allocateInstance(FakeUpgrade.class));
        var supports = List.of(
            Blocks.STONE.defaultBlockState(),
            Blocks.AIR.defaultBlockState(),
            Blocks.OAK_PLANKS.defaultBlockState(),
            Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.BOTTOM),
            Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.DOUBLE),
            Blocks.STONE_BRICK_WALL.defaultBlockState(),
            Blocks.OAK_FENCE.defaultBlockState()
        );
        var pos = new BlockPos(8, 8, 8);
        out.println("BEGIN_RESULT");
        if (args.length == 1 && args[0].equals("center")) {
            var candidates = new LinkedHashSet<>(List.of(
                Blocks.STONE, Blocks.AIR, Blocks.OAK_PLANKS, Blocks.STONE_SLAB,
                Blocks.STONE_BRICK_WALL, Blocks.OAK_FENCE, Blocks.GLASS_PANE, Blocks.IRON_BARS,
                Blocks.OAK_STAIRS, Blocks.OAK_TRAPDOOR, Blocks.IRON_CHAIN,
                Blocks.LANTERN, Blocks.SOUL_LANTERN, Blocks.OAK_LEAVES,
                Blocks.SOUL_SAND, Blocks.FARMLAND, Blocks.DIRT_PATH, Blocks.WATER, Blocks.LAVA
            ));
            for (var block : BuiltInRegistries.BLOCK) {
                if (block instanceof WallBlock || block instanceof FenceBlock
                    || block instanceof IronBarsBlock || block instanceof SlabBlock
                    || block instanceof StairBlock || block instanceof TrapDoorBlock) candidates.add(block);
            }
            for (var block : candidates) {
                for (var state : block.getStateDefinition().getPossibleStates()) {
                    blocks.clear();
                    blocks.put(pos, state);
                    var properties = new TreeMap<String, String>();
                    state.getValues().forEach(value -> properties.put(value.property().getName(), value.valueName()));
                    boolean center = state.isFaceSturdy(level, pos, Direction.UP, SupportType.CENTER);
                    out.printf("SUPPORT\t%s\t%s\t%s%n", BuiltInRegistries.BLOCK.getKey(block),
                        new com.google.gson.Gson().toJson(properties), center);
                }
            }
            out.println("END_RESULT");
            return;
        }
        if (args.length == 1 && args[0].equals("floor")) {
            var floorSupports = new ArrayList<>(supports);
            floorSupports.add(Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.TOP));
            floorSupports.add(Blocks.GLASS_PANE.defaultBlockState());
            floorSupports.add(Blocks.OAK_STAIRS.defaultBlockState());
            floorSupports.add(Blocks.OAK_STAIRS.defaultBlockState().setValue(BlockStateProperties.HALF, Half.TOP));
            floorSupports.add(Blocks.OAK_LEAVES.defaultBlockState());
            floorSupports.add(Blocks.SOUL_SAND.defaultBlockState());
            floorSupports.add(Blocks.FARMLAND.defaultBlockState());
            floorSupports.add(Blocks.DIRT_PATH.defaultBlockState());
            floorSupports.add(Blocks.OAK_TRAPDOOR.defaultBlockState());
            floorSupports.add(Blocks.IRON_CHAIN.defaultBlockState());
            floorSupports.add(Blocks.IRON_CHAIN.defaultBlockState().setValue(BlockStateProperties.AXIS, Direction.Axis.X));
            floorSupports.add(Blocks.LANTERN.defaultBlockState());
            floorSupports.add(Blocks.SOUL_LANTERN.defaultBlockState().setValue(BlockStateProperties.HANGING, true));
            floorSupports.add(Blocks.WATER.defaultBlockState());
            floorSupports.add(Blocks.STONE_BRICK_WALL.defaultBlockState().setValue(BlockStateProperties.UP, false));
            floorSupports.add(Blocks.IRON_BARS.defaultBlockState());
            for (var block : List.of(Blocks.TORCH, Blocks.SOUL_TORCH)) {
                for (int index = 0; index < floorSupports.size(); index++) {
                    blocks.clear();
                    blocks.put(pos, block.defaultBlockState());
                    blocks.put(pos.below(), floorSupports.get(index));
                    writes = 0;
                    flags = -1;
                    ShortList[] marks = {new ShortArrayList()};
                    marks[0].add(ProtoChunk.packOffsetCoordinates(pos));
                    set(chunk, "postProcessing", marks);
                    set(chunk, "pendingBlockEntities", new HashMap<BlockPos, CompoundTag>());
                    chunk.postProcessGeneration(level);
                    var after = blocks.get(pos);
                    out.printf("%s up %d %s %d %d%n", BuiltInRegistries.BLOCK.getKey(block),
                        index, BuiltInRegistries.BLOCK.getKey(after.getBlock()), writes, flags);
                }
            }
            out.println("END_RESULT");
            return;
        }
        for (var block : List.of(Blocks.WALL_TORCH, Blocks.SOUL_WALL_TORCH)) {
            for (var facing : List.of(Direction.NORTH, Direction.SOUTH, Direction.WEST, Direction.EAST)) {
                for (int index = 0; index < supports.size(); index++) {
                    var state = block.defaultBlockState().setValue(WallTorchBlock.FACING, facing);
                    blocks.clear();
                    blocks.put(pos, state);
                    blocks.put(pos.relative(facing.getOpposite()), supports.get(index));
                    writes = 0;
                    flags = -1;
                    ShortList[] marks = {new ShortArrayList()};
                    marks[0].add(ProtoChunk.packOffsetCoordinates(pos));
                    set(chunk, "postProcessing", marks);
                    set(chunk, "pendingBlockEntities", new HashMap<BlockPos, CompoundTag>());
                    chunk.postProcessGeneration(level);
                    var after = blocks.get(pos);
                    out.printf("%s %s %d %s %d %d%n", BuiltInRegistries.BLOCK.getKey(block),
                        facing.getSerializedName(), index, BuiltInRegistries.BLOCK.getKey(after.getBlock()),
                        writes, flags);
                }
            }
        }
        out.println("END_RESULT");
    }
}
