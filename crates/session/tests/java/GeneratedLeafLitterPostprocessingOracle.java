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
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.SlabType;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.lighting.LightEngine;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.*;

/** Run real LevelChunk postprocessing for marked leaf litter. */
public class GeneratedLeafLitterPostprocessingOracle {
    static final BlockPos POS = new BlockPos(8, 8, 8);
    static final Map<BlockPos, BlockState> states = new HashMap<>();
    static LevelTicks<Block> blocks;
    static LevelTicks<Fluid> fluids;
    static RandomSource random;
    static int writes, flags, tickAttempts, lights;
    static boolean isolated;
    static LevelChunkSection watchedSection;
    static final List<Boolean> statuses = new ArrayList<>();

    static BlockState get(BlockPos pos) {
        return states.getOrDefault(pos, isolated ? Blocks.AIR.defaultBlockState() : Blocks.STONE.defaultBlockState());
    }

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
            return get(pos);
        }
        @Override public RandomSource getRandom() { return random; }
        @Override public LevelTicks<Block> getBlockTicks() { return blocks; }
        @Override public LevelTicks<Fluid> getFluidTicks() { return fluids; }
        @Override public long getGameTime() { return 100; }
        @Override public long nextSubTickCount() { return tickAttempts++; }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int updateFlags, int depth) {
            var old = get(pos);
            if (old == state) return false;
            if (watchedSection != null) {
                boolean before = watchedSection.hasOnlyAir();
                watchedSection.setBlockState(pos.getX() & 15, pos.getY() & 15, pos.getZ() & 15, state);
                boolean after = watchedSection.hasOnlyAir();
                if (before != after) statuses.add(!after);
            }
            if (LightEngine.hasDifferentLightProperties(old, state)) lights++;
            writes++;
            flags = updateFlags;
            states.put(pos.immutable(), state);
            return true;
        }
    }

    static class FakeChunk extends LevelChunk {
        FakeChunk() { super((Level) null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return new ChunkPos(0, 0); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return get(pos);
        }
    }

    static class FakeUpgrade extends UpgradeData {
        FakeUpgrade() { super(new CompoundTag(), LevelHeightAccessor.create(0, 16)); }
        @Override public void upgrade(LevelChunk chunk) { }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        var chunk = (FakeChunk) unsafe.allocateInstance(FakeChunk.class);
        set(chunk, "upgradeData", unsafe.allocateInstance(FakeUpgrade.class));
        var supports = List.of(
            Blocks.STONE.defaultBlockState(), Blocks.AIR.defaultBlockState(),
            Blocks.DIRT.defaultBlockState(), Blocks.GRASS_BLOCK.defaultBlockState(),
            Blocks.OAK_PLANKS.defaultBlockState(),
            Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.BOTTOM),
            Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.TOP),
            Blocks.STONE_SLAB.defaultBlockState().setValue(SlabBlock.TYPE, SlabType.DOUBLE),
            Blocks.OAK_FENCE.defaultBlockState(), Blocks.DARK_OAK_LEAVES.defaultBlockState(),
            Blocks.AZALEA.defaultBlockState(), Blocks.WATER.defaultBlockState()
        );
        isolated = args.length > 0 && args[0].equals("section");
        out.println("BEGIN_RESULT");
        for (var facing : List.of(Direction.NORTH, Direction.SOUTH, Direction.WEST, Direction.EAST)) {
            for (int amount = 1; amount <= 4; amount++) {
                var litter = Blocks.LEAF_LITTER.defaultBlockState()
                    .setValue(LeafLitterBlock.FACING, facing).setValue(SegmentableBlock.AMOUNT, amount);
                if (!litter.getFluidState().isEmpty() || litter.hasBlockEntity() || PoiTypes.hasPoi(litter)
                        || litter.getPostProcessPos(null, POS) != null
                        || LightEngine.hasDifferentLightProperties(litter, Blocks.AIR.defaultBlockState())) {
                    throw new AssertionError("unsupported leaf litter side effects: " + litter);
                }
                for (int support = 0; support < supports.size(); support++) {
                    if (isolated && support != 1) continue;
                    states.clear(); states.put(POS, litter); states.put(POS.below(), supports.get(support));
                    writes = 0; flags = -1; tickAttempts = 0; lights = 0; random = RandomSource.create(-17L);
                    statuses.clear(); watchedSection = null;
                    if (isolated) {
                        watchedSection = new LevelChunkSection(new PalettedContainer<>(Blocks.AIR.defaultBlockState(),
                            Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY)), null);
                        watchedSection.setBlockState(POS.getX(), POS.getY(), POS.getZ(), litter);
                        if (watchedSection.hasOnlyAir()) throw new AssertionError("initial section is empty");
                    }
                    blocks = new LevelTicks<>(p -> true); fluids = new LevelTicks<>(p -> true);
                    var blockTicks = new LevelChunkTicks<Block>(); var fluidTicks = new LevelChunkTicks<Fluid>();
                    blocks.addContainer(new ChunkPos(0, 0), blockTicks);
                    fluids.addContainer(new ChunkPos(0, 0), fluidTicks);
                    ShortList[] marks = {new ShortArrayList()};
                    marks[0].add(ProtoChunk.packOffsetCoordinates(POS));
                    set(chunk, "postProcessing", marks);
                    set(chunk, "pendingBlockEntities", new HashMap<BlockPos, CompoundTag>());
                    chunk.postProcessGeneration(level);
                    var after = states.get(POS);
                    if (!after.isAir() && after != litter) throw new AssertionError("litter state changed");
                    if (isolated) {
                        if (!statuses.equals(List.of(false)) || !watchedSection.hasOnlyAir())
                            throw new AssertionError("section status differs: " + statuses);
                        out.printf("S %s %d %s %d %d %d %s %d %d %d %d%n",
                            facing.getSerializedName(), amount, BuiltInRegistries.BLOCK.getKey(after.getBlock()),
                            writes, flags, lights, statuses.getFirst(), tickAttempts, blockTicks.pack(100).size(),
                            fluidTicks.pack(100).size(), random.nextInt());
                        continue;
                    }
                    out.printf("%s %d %d %s %d %d %d %d %d %d%n",
                        facing.getSerializedName(), amount, support, BuiltInRegistries.BLOCK.getKey(after.getBlock()),
                        writes, flags, tickAttempts, blockTicks.pack(100).size(), fluidTicks.pack(100).size(),
                        random.nextInt());
                }
            }
        }
        out.println("END_RESULT");
    }
}
