import com.google.gson.*;
import java.lang.reflect.Method;
import java.nio.file.*;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.sounds.SoundSource;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.DoorBlock;
import net.minecraft.world.level.block.TrapDoorBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.redstone.Orientation;

public class DoorPowerOracle {
    static class World extends ServerLevel {
        BlockState written;
        RandomSource random;
        int flags, waterDelay, power;
        String sound, category, event;
        StringBuilder trace;
        float volume, pitch;
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public boolean hasNeighborSignal(BlockPos pos) {
            return pos.equals(BlockPos.ZERO) ? (power & 1) != 0 : (power & 2) != 0;
        }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            written = state; this.flags = flags; trace.append('B'); return true;
        }
        @Override public void scheduleTick(BlockPos pos, Fluid fluid, int delay) {
            waterDelay = delay; trace.append('W');
        }
        @Override public void playSound(Entity source, BlockPos pos, SoundEvent event,
                SoundSource category, float volume, float pitch) {
            if (source != null) throw new AssertionError("unexpected sound source");
            sound = event.location().toString(); this.category = category.name();
            this.volume = volume; this.pitch = pitch; trace.append('S');
        }
        @Override public void gameEvent(Entity source, Holder<GameEvent> event, BlockPos pos) {
            if (source != null) throw new AssertionError("unexpected game event source");
            this.event = event == GameEvent.BLOCK_OPEN ? "block_open"
                : event == GameEvent.BLOCK_CLOSE ? "block_close" : "other";
            trace.append('E');
        }
    }
    static JsonObject properties(BlockState state) {
        JsonObject out = new JsonObject();
        state.getValues().forEach(value -> out.addProperty(value.property().getName(), value.valueName()));
        return out;
    }
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        Method door = DoorBlock.class.getDeclaredMethod("neighborChanged", BlockState.class,
            Level.class, BlockPos.class, Block.class, Orientation.class, boolean.class);
        Method trapdoor = TrapDoorBlock.class.getDeclaredMethod("neighborChanged", BlockState.class,
            Level.class, BlockPos.class, Block.class, Orientation.class, boolean.class);
        door.setAccessible(true); trapdoor.setAccessible(true);
        JsonArray rows = new JsonArray();
        for (var block : BuiltInRegistries.BLOCK) {
            boolean isDoor = block instanceof DoorBlock;
            if (!isDoor && !(block instanceof TrapDoorBlock)) continue;
            String id = BuiltInRegistries.BLOCK.getKey(block).toString();
            for (var state : block.getStateDefinition().getPossibleStates())
                for (int power = 0; power < (isDoor ? 4 : 2); power++)
                    for (boolean same : new boolean[]{false, true}) {
                        world.written = null; world.flags = -1; world.waterDelay = -1;
                        world.sound = null; world.category = null; world.event = null;
                        world.volume = 0; world.pitch = 0; world.power = power;
                        world.trace = new StringBuilder(); world.random = RandomSource.create(42);
                        (isDoor ? door : trapdoor).invoke(block, state, world, BlockPos.ZERO,
                            same ? block : Blocks.STONE, null, false);
                        JsonObject row = new JsonObject();
                        row.addProperty("id", id); row.add("before", properties(state));
                        row.addProperty("door", isDoor); row.addProperty("power", power);
                        row.addProperty("same", same);
                        row.add("after", world.written == null ? JsonNull.INSTANCE : properties(world.written));
                        row.addProperty("flags", world.flags); row.addProperty("water_delay", world.waterDelay);
                        row.addProperty("sound", world.sound); row.addProperty("category", world.category);
                        row.addProperty("volume", world.volume); row.addProperty("pitch", world.pitch);
                        row.addProperty("event", world.event); row.addProperty("trace", world.trace.toString());
                        row.addProperty("next_random", world.random.nextInt());
                        rows.add(row);
                    }
        }
        Files.writeString(Path.of(args[0]), new GsonBuilder().serializeNulls().create().toJson(rows));
    }
}
