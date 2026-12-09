import java.lang.reflect.Field;
import java.util.*;
import it.unimi.dsi.fastutil.shorts.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.lighting.LightEngine;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.*;

/** Exercise actual LevelChunk postprocessing with an independently bound support tag. */
public class GeneratedShortGrassPostprocessingOracle {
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
                boolean wasEmpty = watchedSection.hasOnlyAir();
                watchedSection.setBlockState(pos.getX() & 15, pos.getY() & 15, pos.getZ() & 15, state);
                boolean isEmpty = watchedSection.hasOnlyAir();
                if (wasEmpty != isEmpty) statuses.add(!isEmpty);
            }
            if (LightEngine.hasDifferentLightProperties(old, state)) lights++;
            writes++; flags = updateFlags; states.put(pos.immutable(), state); return true;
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
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        var supports = List.of(Blocks.STONE, Blocks.AIR, Blocks.DIRT, Blocks.GRASS_BLOCK,
                Blocks.FARMLAND, Blocks.OAK_LEAVES, Blocks.WATER, Blocks.OAK_SLAB);
        isolated = args.length > 0 && args[0].equals("section");
        if (isolated) supports = List.of(Blocks.AIR);
        out.println("BEGIN_RESULT");
        for (var plant : List.of(Blocks.SHORT_GRASS, Blocks.FERN, Blocks.DANDELION, Blocks.POPPY)) {
        var grass = plant.defaultBlockState();
        if (plant.getStateDefinition().getPossibleStates().size() != 1
                || !grass.getFluidState().isEmpty() || grass.hasBlockEntity() || PoiTypes.hasPoi(grass)
                || grass.getPostProcessPos(null, POS) != null
                || LightEngine.hasDifferentLightProperties(grass, Blocks.AIR.defaultBlockState())) {
            throw new AssertionError("unsupported vegetation side effects: " + grass);
        }
        for (var support : supports) for (boolean tagged : List.of(false, true)) {
            if (isolated && tagged) continue;
            bind.invoke(support.builtInRegistryHolder(), tagged ? List.of(BlockTags.SUPPORTS_VEGETATION) : List.of());
            states.clear(); states.put(POS, grass); states.put(POS.below(), support.defaultBlockState());
            writes = 0; flags = -1; tickAttempts = 0; lights = 0; random = RandomSource.create(-17L);
            statuses.clear(); watchedSection = null;
            if (isolated) {
                watchedSection = new LevelChunkSection(new PalettedContainer<>(Blocks.AIR.defaultBlockState(),
                    Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY)), null);
                watchedSection.setBlockState(POS.getX(), POS.getY(), POS.getZ(), grass);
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
            if (!after.isAir() && after != grass) throw new AssertionError("short grass state changed");
            if (isolated) {
                if (!statuses.equals(List.of(false)) || !watchedSection.hasOnlyAir())
                    throw new AssertionError("section status differs: " + statuses);
                out.printf("S %s %s %d %d %d %s %d %d %d %d%n",
                    BuiltInRegistries.BLOCK.getKey(plant).getPath(), BuiltInRegistries.BLOCK.getKey(after.getBlock()).getPath(),
                    writes, flags, lights, statuses.getFirst(), tickAttempts, blockTicks.pack(100).size(),
                    fluidTicks.pack(100).size(), random.nextInt());
                continue;
            }
            out.printf("%s %s %s %s %d %d %d %d %d %d%n",
                BuiltInRegistries.BLOCK.getKey(plant).getPath(), BuiltInRegistries.BLOCK.getKey(support).getPath(), tagged,
                BuiltInRegistries.BLOCK.getKey(after.getBlock()).getPath(), writes, flags,
                tickAttempts, blockTicks.pack(100).size(), fluidTicks.pack(100).size(), random.nextInt());
        }
        }
        out.println("END_RESULT");
    }
}
