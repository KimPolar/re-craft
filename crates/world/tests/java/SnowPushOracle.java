import com.google.gson.JsonArray;
import com.google.gson.JsonNull;
import com.google.gson.JsonParser;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.SnowLayerBlock;
import net.minecraft.world.phys.AABB;

/** Run the actual Java block-expansion routine with a recorded entity. */
public class SnowPushOracle {
    static class ProbeEntity extends ItemEntity {
        boolean moved;
        double delta;

        ProbeEntity() { super(null, (Level) null); }

        @Override public void teleportRelative(double x, double y, double z) {
            if (x != 0 || z != 0) throw new AssertionError("unexpected horizontal movement");
            moved = true;
            delta = y;
        }
    }

    static class World extends ServerLevel {
        ProbeEntity entity;

        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }

        @Override public List<Entity> getEntities(Entity except, AABB area, Predicate<? super Entity> predicate) {
            return entity.getBoundingBox().intersects(area) && predicate.test(entity)
                ? List.of(entity) : List.of();
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var entity = (ProbeEntity) unsafe.allocateInstance(ProbeEntity.class);
        world.entity = entity;
        var input = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var entry : input) {
            var values = entry.getAsJsonArray();
            var pos = new BlockPos(values.get(0).getAsInt(), values.get(1).getAsInt(), values.get(2).getAsInt());
            int layers = values.get(3).getAsInt();
            var oldState = Blocks.SNOW.defaultBlockState().setValue(SnowLayerBlock.LAYERS, layers);
            var newState = oldState.setValue(SnowLayerBlock.LAYERS, layers + 1);
            entity.setBoundingBox(new AABB(values.get(4).getAsDouble(), values.get(5).getAsDouble(),
                values.get(6).getAsDouble(), values.get(7).getAsDouble(), values.get(8).getAsDouble(),
                values.get(9).getAsDouble()));
            entity.moved = false;
            entity.delta = 0;
            Block.pushEntitiesUp(oldState, newState, world, pos);
            if (entity.moved) output.add(entity.delta);
            else output.add(JsonNull.INSTANCE);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
