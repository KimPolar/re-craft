import java.lang.reflect.*;
import java.util.*;
import java.util.concurrent.atomic.AtomicLong;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.attribute.EnvironmentAttributes;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.storage.LevelData;
import net.minecraft.world.ticks.*;

public class ConvertedFeatureTickOracle {
    static sun.misc.Unsafe unsafe;

    static void set(Object object, String name, Object value) throws Exception {
        var field = WorldGenRegion.class.getDeclaredField(name);
        unsafe.putObject(object, unsafe.objectFieldOffset(field), value);
    }

    static WorldGenRegion region(LevelChunkTicks<Block> fullBlocks,
                                 ProtoChunkTicks<Block> protoBlocks,
                                 LevelChunkTicks<Fluid> fullFluids,
                                 ProtoChunkTicks<Fluid> protoFluids,
                                 boolean fastLava) throws Exception {
        var result = (WorldGenRegion) unsafe.allocateInstance(WorldGenRegion.class);
        var data = (LevelData) Proxy.newProxyInstance(LevelData.class.getClassLoader(),
            new Class<?>[] { LevelData.class }, (object, method, args) -> {
                if (method.getName().equals("getGameTime")) return 100L;
                throw new UnsupportedOperationException(method.getName());
            });
        var blocks = new WorldGenTickAccess<Block>(pos ->
            pos.getX() >= 16 ? protoBlocks : fullBlocks);
        var fluids = new WorldGenTickAccess<Fluid>(pos ->
            pos.getX() >= 16 ? protoFluids : fullFluids);
        set(result, "levelData", data);
        set(result, "subTickCount", new AtomicLong());
        set(result, "blockTicks", blocks);
        set(result, "fluidTicks", fluids);
        var attributes = EnvironmentAttributeMap.builder()
            .set(EnvironmentAttributes.FAST_LAVA, fastLava).build();
        set(result, "environmentAttributes", EnvironmentAttributeSystem.builder()
            .addConstantLayer(attributes).build());
        return result;
    }

    static String position(BlockPos pos) {
        return pos.getX() + "," + pos.getY() + "," + pos.getZ();
    }

    static String blockTicks(LevelChunkTicks<Block> ticks) {
        var entries = new ArrayList<String>();
        ScheduledTick<Block> tick;
        while ((tick = ticks.poll()) != null)
            entries.add(BuiltInRegistries.BLOCK.getKey(tick.type()) + "@" + position(tick.pos())
                + ":" + tick.triggerTick() + ":" + tick.subTickOrder());
        return String.join(";", entries);
    }

    static String fluidTicks(LevelChunkTicks<Fluid> ticks) {
        var entries = new ArrayList<String>();
        ScheduledTick<Fluid> tick;
        while ((tick = ticks.poll()) != null)
            entries.add(BuiltInRegistries.FLUID.getKey(tick.type()) + "@" + position(tick.pos())
                + ":" + tick.triggerTick() + ":" + tick.subTickOrder());
        return String.join(";", entries);
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var fullBlocks = new LevelChunkTicks<Block>(List.of(
            new SavedTick<>(Blocks.SAND, new BlockPos(8, 8, 8), 0, TickPriority.NORMAL)));
        var fullFluids = new LevelChunkTicks<Fluid>(List.of());
        var protoBlocks = new ProtoChunkTicks<Block>();
        var protoFluids = new ProtoChunkTicks<Fluid>();
        var level = region(fullBlocks, protoBlocks, fullFluids, protoFluids, false);
        level.scheduleTick(new BlockPos(16, 4, 0), Blocks.DIAMOND_BLOCK, 1);
        level.scheduleTick(new BlockPos(16, 4, 0), Blocks.DIAMOND_BLOCK, 1);
        level.scheduleTick(new BlockPos(0, 10, 0), Blocks.CAVE_AIR, 0);
        level.scheduleTick(new BlockPos(0, 10, 0), Blocks.CAVE_AIR, 0);
        level.scheduleTick(new BlockPos(1, 9, 0), Fluids.WATER, 0);
        level.scheduleTick(new BlockPos(17, 9, 0), Fluids.WATER, 0);
        level.scheduleTick(new BlockPos(2, 3, 0), Blocks.STONE, 1);
        var random = RandomSource.create(1);
        Blocks.WATER.defaultBlockState().updateShape(level, level, new BlockPos(3, 3, 0),
            Direction.EAST, new BlockPos(4, 3, 0), Blocks.STONE.defaultBlockState(), random);
        Blocks.SAND.defaultBlockState().updateShape(level, level, new BlockPos(4, 3, 0),
            Direction.EAST, new BlockPos(5, 3, 0), Blocks.STONE.defaultBlockState(), random);
        Blocks.SAND.defaultBlockState().updateShape(level, level, new BlockPos(8, 8, 8),
            Direction.EAST, new BlockPos(9, 8, 8), Blocks.STONE.defaultBlockState(), random);
        var nextLevel = region(fullBlocks, protoBlocks, fullFluids, protoFluids, false);
        nextLevel.scheduleTick(new BlockPos(5, 10, 0), Blocks.CAVE_AIR, 0);
        fullBlocks.unpack(100);
        fullFluids.unpack(100);

        var protoBlockLines = new ArrayList<String>();
        for (var tick : protoBlocks.scheduledTicks())
            protoBlockLines.add(BuiltInRegistries.BLOCK.getKey(tick.type()) + "@"
                + position(tick.pos()) + ":" + tick.delay());
        var protoFluidLines = new ArrayList<String>();
        for (var tick : protoFluids.scheduledTicks())
            protoFluidLines.add(BuiltInRegistries.FLUID.getKey(tick.type()) + "@"
                + position(tick.pos()) + ":" + tick.delay());
        out.println("BEGIN_RESULT");
        out.println("blocks " + blockTicks(fullBlocks));
        out.println("fluids " + fluidTicks(fullFluids));
        out.println("proto_blocks " + String.join(";", protoBlockLines));
        out.println("proto_fluids " + String.join(";", protoFluidLines));
        for (boolean fastLava : List.of(false, true)) {
            var lavaTicks = new LevelChunkTicks<Fluid>(List.of());
            var lavaLevel = region(new LevelChunkTicks<Block>(List.of()),
                new ProtoChunkTicks<Block>(), lavaTicks, new ProtoChunkTicks<Fluid>(), fastLava);
            Blocks.LAVA.defaultBlockState().updateShape(lavaLevel, lavaLevel, new BlockPos(3, 3, 0),
                Direction.EAST, new BlockPos(4, 3, 0), Blocks.STONE.defaultBlockState(), random);
            var tick = lavaTicks.poll();
            out.println("lava " + fastLava + " " + tick.triggerTick() + " " + tick.subTickOrder());
        }
        out.println("END_RESULT");
    }
}
