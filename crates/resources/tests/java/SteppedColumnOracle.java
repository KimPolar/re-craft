import java.lang.reflect.Proxy;
import java.util.*;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.feature.SteppedColumnClusterFeature;
import net.minecraft.world.level.levelgen.feature.stateproviders.*;
import net.minecraft.world.level.levelgen.presets.WorldPresets;

public class SteppedColumnOracle {
    static BlockState initial(int profile, BlockPos pos) {
        int x = pos.getX(), y = pos.getY(), z = pos.getZ();
        if (y < 0 || y >= 16) return Blocks.VOID_AIR.defaultBlockState();
        if (profile == 2) return Blocks.NETHERRACK.defaultBlockState();
        int floor = profile == 0 ? 7 : 6 + Math.floorMod(x * 13 + z * 7, 4);
        int pattern = Math.floorMod(x * 5 + z * 3, 17);
        if (y == floor && pattern == 0) return Blocks.BEDROCK.defaultBlockState();
        if (y == floor && pattern == 1) return Blocks.SOUL_SAND.defaultBlockState();
        if (y <= floor) return Blocks.NETHERRACK.defaultBlockState();
        if (profile == 1 && y == floor + 1 && pattern == 2) return Blocks.BASALT.defaultBlockState();
        if (profile == 1 && y == floor + 1 && pattern == 3) return Blocks.LAVA.defaultBlockState();
        return Blocks.AIR.defaultBlockState();
    }

    static WorldGenLevel world(int profile, int mode, List<String> events) {
        var blocks = new HashMap<BlockPos, BlockState>();
        return (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (object, method, args) -> {
                if (method.getName().equals("getMinY")) return 0;
                if (method.getName().equals("getMaxY")) return 15;
                if (method.getName().equals("getHeight") && (args == null || args.length == 0)) return 16;
                var pos = (BlockPos) args[0];
                var old = blocks.getOrDefault(pos, initial(profile, pos));
                return switch (method.getName()) {
                    case "getBlockState" -> old;
                    case "isStateAtPosition" -> ((Predicate<BlockState>)args[1]).test(old);
                    case "setBlockAndUpdate" -> {
                        var state = (BlockState) args[1];
                        boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && mode != 2
                            && (mode == 0 || (Math.abs(pos.getX() - 8) <= 1 && Math.abs(pos.getZ() - 8) <= 1));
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
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var generator = WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup())
            .get(LevelStem.NETHER).orElseThrow().generator();
        var replace = BlockPredicate.matchesBlocks(Blocks.AIR, Blocks.VOID_AIR, Blocks.LAVA);
        var through = BlockPredicate.matchesBlocks(Blocks.BASALT);
        var forbidden = HolderSet.direct(Blocks.BEDROCK.builtInRegistryHolder(), Blocks.SOUL_SAND.builtInRegistryHolder());
        for (int profile = 0; profile < 3; profile++) for (boolean rule : new boolean[]{false,true})
            for (boolean varying : new boolean[]{false,true}) for (int mode = 0; mode < 3; mode++)
                for (long seed : new long[]{-1,0,1,2,8,42}) {
                    var events = new ArrayList<String>();
                    var level = world(profile, mode, events);
                    BlockStateProvider provider = rule
                        ? RuleBasedStateProvider.ifTrueThenProvide(BlockPredicate.matchesBlocks(new Vec3i(0,-1,0), List.of(Blocks.NETHERRACK)), Blocks.BASALT)
                        : BlockStateProvider.of(Blocks.BASALT);
                    var cluster = new SteppedColumnClusterFeature(Holder.direct(provider), through, replace, forbidden,
                        varying ? UniformInt.of(0,3) : ConstantInt.of(2),
                        varying ? UniformInt.of(2,5) : ConstantInt.of(4),
                        varying ? UniformInt.of(0,2) : ConstantInt.of(1),
                        varying ? UniformInt.of(1,4) : ConstantInt.of(3));
                    RandomSource random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                    boolean placed = cluster.place(level, generator, random, new BlockPos(8,8,8));
                    out.printf("C %d %s %s %d %d %s %d%n", profile, rule, varying, mode, seed, placed, random.nextLong());
                    for (var event : events) out.println(event);
                }
    }
}
