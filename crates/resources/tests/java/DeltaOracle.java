import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.DeltaFeature;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;

public class DeltaOracle {
    static BlockState initial(int profile, BlockPos pos) {
        int x = pos.getX(), y = pos.getY(), z = pos.getZ();
        if (y < 0 || y >= 16) return Blocks.VOID_AIR.defaultBlockState();
        if (y < 7) return Blocks.NETHERRACK.defaultBlockState();
        if (y == 7) {
            if (profile != 1) return Blocks.NETHERRACK.defaultBlockState();
            Block[] choices = {Blocks.BEDROCK, Blocks.NETHER_BRICKS, Blocks.NETHER_BRICK_FENCE,
                Blocks.NETHER_BRICK_STAIRS, Blocks.NETHER_WART, Blocks.CHEST, Blocks.SPAWNER,
                Blocks.LAVA, Blocks.AIR, Blocks.NETHERRACK, Blocks.NETHERRACK, Blocks.NETHERRACK};
            return choices[Math.floorMod(x * 13 + z * 7, choices.length)].defaultBlockState();
        }
        if (y == 8 && (profile == 2 || (profile == 1 && Math.floorMod(x * 7 + z * 11, 9) == 0)))
            return Blocks.NETHERRACK.defaultBlockState();
        return Blocks.AIR.defaultBlockState();
    }

    static WorldGenLevel world(int profile, int writeMode, List<String> events) {
        var blocks = new HashMap<BlockPos, BlockState>();
        return (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (object, method, args) -> {
                var pos = (BlockPos) args[0];
                return switch (method.getName()) {
                    case "getBlockState" -> blocks.getOrDefault(pos, initial(profile, pos));
                    case "setBlockAndUpdate" -> {
                        var state = (BlockState) args[1];
                        boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && writeMode != 2
                            && (writeMode == 0 || (Math.abs(pos.getX()) <= 1 && Math.abs(pos.getZ()) <= 1));
                        events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ()
                            + " " + net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(state.getBlock())
                            + " 3 " + accepted);
                        if (accepted) blocks.put(pos.immutable(), state);
                        yield accepted;
                    }
                    default -> throw new UnsupportedOperationException(method.toString());
                };
            });
    }

    static IntProvider provider(int kind, boolean rim) {
        return switch (kind) {
            case 0 -> ConstantInt.of(0);
            case 1 -> ConstantInt.of(rim ? 1 : 2);
            default -> UniformInt.of(0, rim ? 2 : 3);
        };
    }

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var pos = new BlockPos(0, 7, 0);
        for (var state : Blocks.LAVA.getStateDefinition().getPossibleStates()) {
            if (state.hasBlockEntity() || PoiTypes.hasPoi(state) || state.getPostProcessPos(null, pos) != null)
                throw new AssertionError("unexpected lava generation effects: " + state);
        }
        var magma = Blocks.MAGMA_BLOCK.defaultBlockState();
        if (magma.hasBlockEntity() || PoiTypes.hasPoi(magma)
            || !pos.above().equals(magma.getPostProcessPos(null, pos)))
            throw new AssertionError("unexpected magma generation effects");
        for (int profile = 0; profile < 3; profile++) for (int size = 0; size < 3; size++)
            for (int rim = 0; rim < 3; rim++) for (int y : new int[]{7, 8})
                for (int mode = 0; mode < 3; mode++) for (long seed = 0; seed < 16; seed++) {
                    var events = new ArrayList<String>();
                    var level = world(profile, mode, events);
                    var feature = new DeltaFeature(Blocks.LAVA.defaultBlockState(), Blocks.MAGMA_BLOCK.defaultBlockState(),
                        provider(size, false), provider(rim, true));
                    RandomSource random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                    boolean placed = feature.place(level, null, random, new BlockPos(0, y, 0));
                    out.printf("C %d %d %d %d %d %d %s %d%n", profile, size, rim, y, mode, seed, placed, random.nextLong());
                    for (var event : events) out.println(event);
                }
    }
}
