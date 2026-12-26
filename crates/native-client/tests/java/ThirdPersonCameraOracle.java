import java.lang.reflect.*;
import java.nio.file.*;
import java.util.*;
import com.google.gson.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.client.Camera;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.network.syncher.SynchedEntityData;
import net.minecraft.resources.Identifier;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.Property;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.storage.ValueInput;
import net.minecraft.world.level.storage.ValueOutput;
import net.minecraft.world.phys.Vec3;
import org.joml.Vector3f;

public class ThirdPersonCameraOracle {
  static class TestLevel extends ClientLevel {
    Map<BlockPos, BlockState> blocks;
    TestLevel() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
    @Override public int getNextEntityId() { return 1; }
    @Override public BlockState getBlockState(BlockPos pos) {
      return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
    }
    @Override public FluidState getFluidState(BlockPos pos) { return Fluids.EMPTY.defaultFluidState(); }
  }
  static class TestEntity extends Entity {
    TestEntity(Level level) { super(EntityTypes.ARMOR_STAND, level); }
    @Override protected void defineSynchedData(SynchedEntityData.Builder builder) {}
    @Override public boolean hurtServer(ServerLevel level, DamageSource source, float amount) { return false; }
    @Override protected void readAdditionalSaveData(ValueInput input) {}
    @Override protected void addAdditionalSaveData(ValueOutput output) {}
  }
  static Field field(Class<?> type, String name) throws Exception {
    var field = type.getDeclaredField(name); field.setAccessible(true); return field;
  }
  static <T extends Comparable<T>> BlockState property(BlockState state, Property<T> prop, String value) {
    return state.setValue(prop, prop.getValue(value).orElseThrow());
  }
  public static void main(String[] args) throws Exception {
    SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
    var uf = field(sun.misc.Unsafe.class, "theUnsafe");
    var unsafe = (sun.misc.Unsafe) uf.get(null);
    var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
    var entity = new TestEntity(level);
    var camera = new Camera();
    camera.setLevel(level); camera.setEntity(entity);
    var position = Camera.class.getDeclaredMethod("setPosition", double.class, double.class, double.class);
    position.setAccessible(true);
    var zoom = Camera.class.getDeclaredMethod("getMaxZoom", float.class); zoom.setAccessible(true);
    var forward = (Vector3f) field(Camera.class, "forwards").get(camera);
    var input = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
    var output = new JsonArray();
    for (var item : input) {
      var row = item.getAsJsonObject();
      var eye = row.getAsJsonArray("eye");
      var direction = row.getAsJsonArray("direction");
      level.blocks = new HashMap<>();
      for (var blockElement : row.getAsJsonArray("blocks")) {
        var block = blockElement.getAsJsonObject();
        var id = Identifier.parse(block.get("name").getAsString());
        var state = BuiltInRegistries.BLOCK.getValue(id).defaultBlockState();
        for (var entry : block.getAsJsonObject("properties").entrySet()) {
          state = property(state, state.getBlock().getStateDefinition().getProperty(entry.getKey()), entry.getValue().getAsString());
        }
        var p = block.getAsJsonArray("position");
        level.blocks.put(new BlockPos(p.get(0).getAsInt(), p.get(1).getAsInt(), p.get(2).getAsInt()), state);
      }
      position.invoke(camera, eye.get(0).getAsDouble(), eye.get(1).getAsDouble(), eye.get(2).getAsDouble());
      forward.set(direction.get(0).getAsFloat(), direction.get(1).getAsFloat(), direction.get(2).getAsFloat());
      output.add((Float) zoom.invoke(camera, 4.0f));
    }
    Files.writeString(Path.of(args[1]), new Gson().toJson(output));
  }
}
