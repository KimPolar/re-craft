import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

/** Run IceBlock.randomTick below its melting threshold without a real world. */
public class IceRandomTickOracle {
    static class World extends ServerLevel {
        int brightness;
        int writes;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public int getBrightness(LightLayer layer, BlockPos pos) { return brightness; }
        @Override public boolean setBlockAndUpdate(BlockPos pos, BlockState state) {
            writes++;
            return true;
        }
        @Override public boolean removeBlock(BlockPos pos, boolean moving) {
            writes++;
            return true;
        }
    }
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        var ice = Blocks.ICE.defaultBlockState();
        System.out.println("BEGIN_RESULT");
        for (int light = 0; light <= 10; light++) {
            world.brightness = light;
            world.writes = 0;
            var random = RandomSource.create(42);
            ice.randomTick(world, new BlockPos(0, 0, 0), random);
            System.out.printf("I %d %d %d %d%n", light, ice.getLightDampening(), world.writes, random.nextInt());
        }
        System.out.println("END_RESULT");
    }
}
