import java.io.*;
import java.nio.file.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.item.BlockItem;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.context.BlockPlaceContext;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.*;
import net.minecraft.world.level.material.*;
import net.minecraft.world.phys.Vec3;

public class DoorPlacementOracle {
    static final Direction[] LOOKS = {Direction.NORTH, Direction.EAST, Direction.SOUTH, Direction.WEST};
    static final double[] FRACTIONS = {0.25, 0.5, Math.nextUp(0.5), 0.75};
    static class World extends ClientLevel {
        Map<BlockPos, BlockState> blocks;
        int fluid, power;
        World() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) {
            return switch (fluid) {
                case 1 -> Fluids.WATER.defaultFluidState();
                case 2 -> Fluids.FLOWING_WATER.defaultFluidState();
                case 3 -> Fluids.LAVA.defaultFluidState();
                default -> Fluids.EMPTY.defaultFluidState();
            };
        }
        @Override public boolean hasNeighborSignal(BlockPos pos) {
            return pos.equals(BlockPos.ZERO) ? (power & 1) != 0 : (power & 2) != 0;
        }
        @Override public int getMaxY() { return 319; }
    }
    static class Context extends BlockPlaceContext {
        Level world;
        Direction look, face;
        double x, y, z;
        boolean replace;
        Context() { super(null, null, null, null, null); }
        @Override public Level getLevel() { return world; }
        @Override public BlockPos getClickedPos() { return BlockPos.ZERO; }
        @Override public Direction getHorizontalDirection() { return look; }
        @Override public Direction getClickedFace() { return face; }
        @Override public Vec3 getClickLocation() { return new Vec3(x, y, z); }
        @Override public boolean replacingClickedOnBlock() { return replace; }
        @Override public ItemStack getItemInHand() { return ItemStack.EMPTY; }
    }
    static BlockState low(int kind) {
        return switch (kind) {
            case 1 -> Blocks.STONE.defaultBlockState();
            case 2 -> Blocks.OAK_DOOR.defaultBlockState();
            case 3 -> Blocks.OAK_DOOR.defaultBlockState().setValue(DoorBlock.HALF, DoubleBlockHalf.UPPER);
            case 4 -> Blocks.BIRCH_DOOR.defaultBlockState();
            default -> Blocks.AIR.defaultBlockState();
        };
    }
    static BlockState high(int kind) {
        return switch (kind) {
            case 1 -> Blocks.STONE.defaultBlockState();
            case 2 -> Blocks.OAK_SLAB.defaultBlockState();
            default -> Blocks.AIR.defaultBlockState();
        };
    }
    static void writeDoor(DataOutputStream out, BlockState state) throws IOException {
        out.writeByte(state.getValue(DoorBlock.FACING).get3DDataValue());
        out.writeByte(state.getValue(DoorBlock.HINGE) == DoorHingeSide.RIGHT ? 1 : 0);
        out.writeByte(state.getValue(DoorBlock.OPEN) ? 1 : 0);
        out.writeByte(state.getValue(DoorBlock.POWERED) ? 1 : 0);
    }
    static void writeTrapdoor(DataOutputStream out, BlockState state) throws IOException {
        out.writeByte(state.getValue(TrapDoorBlock.FACING).get3DDataValue());
        out.writeByte(state.getValue(TrapDoorBlock.HALF) == Half.TOP ? 1 : 0);
        out.writeByte(state.getValue(TrapDoorBlock.OPEN) ? 1 : 0);
        out.writeByte(state.getValue(TrapDoorBlock.POWERED) ? 1 : 0);
        out.writeByte(state.getValue(TrapDoorBlock.WATERLOGGED) ? 1 : 0);
    }
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var ctx = (Context) unsafe.allocateInstance(Context.class);
        world.blocks = new HashMap<>();
        ctx.world = world;
        ctx.face = Direction.UP;
        ctx.y = 0.5;
        try (var out = new DataOutputStream(Files.newOutputStream(Path.of(args[0])))) {
            for (var look : LOOKS) for (double x : FRACTIONS) for (double z : FRACTIONS)
                for (int left = 0; left < 5; left++) for (int right = 0; right < 5; right++)
                    for (int leftHigh = 0; leftHigh < 3; leftHigh++) for (int rightHigh = 0; rightHigh < 3; rightHigh++)
                        for (int power = 0; power < 4; power++) {
                            ctx.look = look; ctx.x = x; ctx.z = z; world.power = power;
                            world.blocks.clear();
                            var l = BlockPos.ZERO.relative(look.getCounterClockWise());
                            var r = BlockPos.ZERO.relative(look.getClockWise());
                            world.blocks.put(l, low(left));
                            world.blocks.put(r, low(right));
                            world.blocks.put(l.above(), high(leftHigh));
                            world.blocks.put(r.above(), high(rightHigh));
                            writeDoor(out, Blocks.OAK_DOOR.getStateForPlacement(ctx));
                        }
            world.blocks.clear();
            for (var look : LOOKS) for (var face : Direction.values()) for (boolean replace : new boolean[]{false, true})
                for (double y : FRACTIONS) for (int fluid = 0; fluid < 4; fluid++) for (int power = 0; power < 2; power++) {
                    ctx.look = look; ctx.face = face; ctx.replace = replace; ctx.y = y;
                    world.fluid = fluid; world.power = power;
                    writeTrapdoor(out, Blocks.OAK_TRAPDOOR.getStateForPlacement(ctx));
                }
        }
        ctx.look = Direction.NORTH; ctx.face = Direction.WEST; ctx.replace = false;
        ctx.x = 0.75; ctx.y = 0.75; ctx.z = 0.25; world.fluid = 1; world.power = 1;
        world.blocks.clear();
        var ids = new ArrayList<String>();
        for (var item : BuiltInRegistries.ITEM) {
            if (!(item instanceof BlockItem blockItem)) continue;
            var block = blockItem.getBlock();
            if (!(block instanceof DoorBlock) && !(block instanceof TrapDoorBlock)) continue;
            var actual = block.getStateForPlacement(ctx);
            var expected = block instanceof DoorBlock
                ? Blocks.OAK_DOOR.getStateForPlacement(ctx) : Blocks.OAK_TRAPDOOR.getStateForPlacement(ctx);
            for (var property : expected.getProperties())
                if (!Objects.equals(expected.getValue(property), actual.getValue(property)))
                    throw new AssertionError(BuiltInRegistries.ITEM.getKey(item) + " " + property);
            ids.add(BuiltInRegistries.ITEM.getKey(item).toString());
        }
        Collections.sort(ids);
        Files.write(Path.of(args[1]), ids);
    }
}
