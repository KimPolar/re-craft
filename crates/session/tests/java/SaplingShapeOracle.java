import java.lang.reflect.Proxy;
import java.util.Collection;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.ScheduledTickAccess;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.SaplingBlock;
import net.minecraft.world.level.block.SnowyBlock;
import net.minecraft.world.level.block.state.BlockState;

/** Exercise shape-only callbacks around a stage-0-to-1 sapling write. */
public class SaplingShapeOracle {
    private static final BlockPos POSITION = BlockPos.ZERO;

    private static final class World extends ServerLevel {
        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }
        @Override
        public BlockState getBlockState(BlockPos position) {
            throw new AssertionError("unexpected shape read: " + position);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var ticks = (ScheduledTickAccess) Proxy.newProxyInstance(
                ScheduledTickAccess.class.getClassLoader(), new Class<?>[] {ScheduledTickAccess.class},
                (proxy, method, parameters) -> { throw new AssertionError("unexpected scheduled tick"); });
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        var sapling = Blocks.OAK_SAPLING.defaultBlockState().setValue(SaplingBlock.STAGE, 1);
        var states = List.of(
                Blocks.AIR.defaultBlockState(), Blocks.CAVE_AIR.defaultBlockState(),
                Blocks.VOID_AIR.defaultBlockState(), Blocks.STONE.defaultBlockState(),
                Blocks.DIRT.defaultBlockState(),
                Blocks.GRASS_BLOCK.defaultBlockState().setValue(SnowyBlock.SNOWY, false),
                Blocks.GRASS_BLOCK.defaultBlockState().setValue(SnowyBlock.SNOWY, true),
                Blocks.PODZOL.defaultBlockState().setValue(SnowyBlock.SNOWY, false),
                Blocks.PODZOL.defaultBlockState().setValue(SnowyBlock.SNOWY, true),
                Blocks.MYCELIUM.defaultBlockState().setValue(SnowyBlock.SNOWY, false),
                Blocks.MYCELIUM.defaultBlockState().setValue(SnowyBlock.SNOWY, true));
        for (boolean snowTag : new boolean[] {false, true}) {
            bind.invoke(Blocks.OAK_SAPLING.builtInRegistryHolder(),
                    snowTag ? List.of(BlockTags.SNOW) : List.of());
            for (var state : states) {
                for (var direction : Direction.values()) {
                    var random = RandomSource.create(-17);
                    var neighbor = POSITION.relative(direction);
                    var updated = state.updateShape(world, ticks, neighbor, direction.getOpposite(),
                            POSITION, sapling, random);
                    var snowy = state.hasProperty(SnowyBlock.SNOWY)
                            ? state.getValue(SnowyBlock.SNOWY).toString() : "none";
                    System.out.printf("N %s %s %s %s %s %d%n",
                            BuiltInRegistries.BLOCK.getKey(state.getBlock()), snowy, direction,
                            snowTag, updated == state, random.nextInt());
                }
            }
        }
    }
}
