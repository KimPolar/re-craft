import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.EndPlatformFeature;

public class EndPlatformOracle {
    static BlockState initial(int profile, BlockPos pos) {
        if (profile == 0) return Blocks.AIR.defaultBlockState();
        if (profile == 1) return Blocks.STONE.defaultBlockState();
        return switch ((pos.getX() ^ pos.getY() ^ pos.getZ()) & 3) {
            case 0 -> Blocks.AIR.defaultBlockState();
            case 1 -> Blocks.OBSIDIAN.defaultBlockState();
            case 2 -> Blocks.STONE.defaultBlockState();
            default -> Blocks.WATER.defaultBlockState();
        };
    }

    static String name(BlockState state) {
        return BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString();
    }

    static WorldGenLevel world(int profile, int mode, List<String> events) {
        Map<BlockPos, BlockState> changes = new HashMap<>();
        return (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (object, method, args) -> {
                var pos = ((BlockPos) args[0]).immutable();
                if (method.getName().equals("getBlockState")) {
                    var state = changes.getOrDefault(pos, initial(profile, pos));
                    events.add("R " + pos.getX() + " " + pos.getY() + " " + pos.getZ() + " " + name(state));
                    return state;
                }
                if (method.getName().equals("setBlockAndUpdate")) {
                    var state = (BlockState) args[1];
                    boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && mode != 2
                        && (mode == 0 || (pos.getX() >= 0 && pos.getX() < 16
                                          && pos.getZ() >= 0 && pos.getZ() < 16));
                    events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ()
                        + " " + name(state) + " 3 " + accepted);
                    if (accepted) changes.put(pos, state);
                    return accepted;
                }
                throw new UnsupportedOperationException(method.toString());
            });
    }

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (var state : List.of(Blocks.AIR.defaultBlockState(), Blocks.OBSIDIAN.defaultBlockState())) {
            if (state.hasBlockEntity() || PoiTypes.hasPoi(state)
                || state.getPostProcessPos(null, BlockPos.ZERO) != null)
                throw new AssertionError("unexpected End platform destination effects");
        }
        for (int x : new int[]{8, 15, Integer.MAX_VALUE})
            for (int y : new int[]{-1, 0, 8, 15, 16, 30})
                for (int profile = 0; profile < 3; profile++)
                    for (int mode = 0; mode < 3; mode++)
                        for (long seed : new long[]{0, 42}) {
                            var events = new ArrayList<String>();
                            var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                            boolean result = new EndPlatformFeature().place(
                                world(profile, mode, events), null, random, new BlockPos(x, y, 8));
                            out.printf("C %d %d %d %d %d %s %d%n", x, y, profile, mode, seed,
                                       result, random.nextLong());
                            for (var event : events) out.println(event);
                        }
    }
}
