import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.EndIslandFeature;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;

public class EndIslandOracle {
    static WorldGenLevel world(int mode, List<String> events) {
        return (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class}, (object, method, args) -> {
                if (!method.getName().equals("setBlockAndUpdate"))
                    throw new UnsupportedOperationException(method.toString());
                var pos = (BlockPos) args[0];
                var state = (BlockState) args[1];
                boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && mode != 2
                    && (mode == 0 || (pos.getX() >= 0 && pos.getX() < 16 && pos.getZ() >= 0 && pos.getZ() < 16));
                events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ()
                    + " " + net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(state.getBlock())
                    + " 3 " + accepted);
                return accepted;
            });
    }

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var stone = Blocks.END_STONE.defaultBlockState();
        if (stone.canBeReplaced() || stone.hasBlockEntity() || PoiTypes.hasPoi(stone)
            || stone.getPostProcessPos(null, BlockPos.ZERO) != null)
            throw new AssertionError("unexpected End stone generation effects");
        for (int x : new int[]{8,15}) for (int y : new int[]{-1,0,4,8,15,16,30})
            for (int mode = 0; mode < 3; mode++) for (long seed : new long[]{-1,0,1,2,8,42,99,12345}) {
                var events = new ArrayList<String>();
                var level = world(mode, events);
                RandomSource random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                boolean placed = new EndIslandFeature().place(level, null, random, new BlockPos(x,y,8));
                out.printf("C %d %d %d %d %s %d%n", x, y, mode, seed, placed, random.nextLong());
                for (var event : events) out.println(event);
            }
    }
}
