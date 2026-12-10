import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.RotatedPillarBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.ReplaceBlobsFeature;

public class ReplaceBlobsOracle {
    static BlockState target(int kind, BlockPos pos) {
        if (kind == 0) return Blocks.NETHERRACK.defaultBlockState();
        return Blocks.OAK_LOG.defaultBlockState().setValue(
            RotatedPillarBlock.AXIS, (pos.getX() & 1) == 0 ? Direction.Axis.X : Direction.Axis.Z);
    }

    static BlockState initial(int kind, int profile, BlockPos pos) {
        int x = pos.getX(), y = pos.getY(), z = pos.getZ();
        if (y < 0 || y >= 16) return Blocks.VOID_AIR.defaultBlockState();
        boolean isTarget = switch (profile) {
            case 0 -> y >= 2 && y <= 12;
            case 1 -> y >= 2 && Math.floorMod(x * 13 + y * 7 + z * 3, 5) != 0;
            default -> y == 1;
        };
        return isTarget ? target(kind, pos) : Blocks.STONE.defaultBlockState();
    }

    static WorldGenLevel world(int kind, int profile, int writeMode, List<String> events) {
        var blocks = new HashMap<BlockPos, BlockState>();
        return (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (object, method, args) -> {
                if (method.getName().equals("getMinY")) return 0;
                if (method.getName().equals("getMaxY")) return 15;
                if (method.getName().equals("getHeight") && (args == null || args.length == 0)) return 16;
                var pos = (BlockPos) args[0];
                return switch (method.getName()) {
                    case "getBlockState" -> blocks.getOrDefault(pos, initial(kind, profile, pos));
                    case "setBlockAndUpdate" -> {
                        var state = (BlockState) args[1];
                        boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && writeMode != 2
                            && (writeMode == 0 || (Math.abs(pos.getX() - 8) <= 1 && Math.abs(pos.getZ() - 8) <= 1));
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

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (int kind = 0; kind < 2; kind++) for (int profile = 0; profile < 3; profile++)
            for (int radius = 0; radius < 4; radius++) for (int y : new int[]{-8, 1, 2, 8, 15, 30})
                for (int writeMode = 0; writeMode < 3; writeMode++) for (long seed : new long[]{-1, 0, 42}) {
                    var events = new ArrayList<String>();
                    var level = world(kind, profile, writeMode, events);
                    IntProvider range = switch (radius) {
                        case 0 -> ConstantInt.of(0);
                        case 1 -> ConstantInt.of(2);
                        case 2 -> UniformInt.of(0, 3);
                        default -> UniformInt.of(3, 7);
                    };
                    var target = kind == 0 ? Blocks.NETHERRACK.defaultBlockState() : Blocks.OAK_LOG.defaultBlockState();
                    var feature = new ReplaceBlobsFeature(target, Blocks.BASALT.defaultBlockState(), range);
                    RandomSource random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                    boolean placed = feature.place(level, null, random, new BlockPos(8, y, 8));
                    out.printf("C %d %d %d %d %d %d %s %d%n", kind, profile, radius, y, writeMode, seed, placed, random.nextLong());
                    for (var event : events) out.println(event);
                }
    }
}
