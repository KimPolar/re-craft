import java.util.Collection;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

public class MushroomSurvivalOracle {
    private static final class World extends ServerLevel {
        BlockState support;
        int brightness;
        int lightReads;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        @Override public BlockState getBlockState(BlockPos pos) {
            if (!pos.equals(new BlockPos(8, 0, 8))) throw new AssertionError(pos);
            return support;
        }

        @Override public int getRawBrightness(BlockPos pos, int subtract) {
            if (!pos.equals(new BlockPos(8, 1, 8)) || subtract != 0) throw new AssertionError(pos);
            lightReads++;
            return brightness;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafe = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafe.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) unsafe.get(null)).allocateInstance(World.class);
        var bindTags = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bindTags.setAccessible(true);
        var blocks = List.of(Blocks.AIR, Blocks.STONE, Blocks.GLASS, Blocks.MYCELIUM,
            Blocks.GRASS_BLOCK, Blocks.PODZOL, Blocks.CRIMSON_NYLIUM, Blocks.WARPED_NYLIUM);
        var names = List.of("air", "stone", "glass", "mycelium", "grass_block", "podzol",
            "crimson_nylium", "warped_nylium");
        for (Block mushroom : List.of(Blocks.BROWN_MUSHROOM, Blocks.RED_MUSHROOM)) {
            for (int i = 0; i < blocks.size(); i++) {
                Block support = blocks.get(i);
                for (boolean tagged : new boolean[] {false, true}) {
                    bindTags.invoke(support.builtInRegistryHolder(), tagged
                        ? List.of(BlockTags.OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT) : List.of());
                    world.support = support.defaultBlockState();
                    for (int brightness : new int[] {0, 12, 13, 15}) {
                        world.brightness = brightness;
                        world.lightReads = 0;
                        boolean result = mushroom.defaultBlockState().canSurvive(world, new BlockPos(8, 1, 8));
                        System.out.printf("S %s %s %s %d %s %d%n",
                            mushroom == Blocks.BROWN_MUSHROOM ? "brown" : "red", names.get(i),
                            tagged, brightness, result, world.lightReads);
                    }
                }
                bindTags.invoke(support.builtInRegistryHolder(), List.of());
            }
        }
    }
}
