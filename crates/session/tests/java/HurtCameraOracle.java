import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.blaze3d.vertex.PoseStack;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.client.renderer.GameRenderer;
import net.minecraft.client.renderer.state.GameRenderState;
import net.minecraft.client.renderer.state.OptionsRenderState;
import net.minecraft.client.renderer.state.level.CameraEntityRenderState;
import net.minecraft.client.renderer.state.level.CameraRenderState;
import net.minecraft.client.player.LocalPlayer;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.Mth;
import sun.misc.Unsafe;

/** Exercises the installed renderer's real hurt/death pose without a window. */
public class HurtCameraOracle {
    static class TestPlayer extends LocalPlayer {
        float health;
        TestPlayer() { super(null, null, null, null, null, null, false, null, null); }
        @Override public float getHealth() { return health; }
        @Override public void setHealth(float value) { health = value; }
    }

    static void setField(Class<?> type, Object instance, String name, Object value)
            throws Exception {
        Field field = type.getDeclaredField(name);
        field.setAccessible(true);
        field.set(instance, value);
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        Unsafe unsafe = (Unsafe) field.get(null);
        GameRenderer renderer = (GameRenderer) unsafe.allocateInstance(GameRenderer.class);
        GameRenderState renderState = (GameRenderState) unsafe.allocateInstance(GameRenderState.class);
        OptionsRenderState options = new OptionsRenderState();
        setField(GameRenderer.class, renderer, "gameRenderState", renderState);
        setField(GameRenderState.class, renderState, "optionsRenderState", options);
        Method bobHurt = GameRenderer.class.getDeclaredMethod("bobHurt", CameraRenderState.class, PoseStack.class);
        bobHurt.setAccessible(true);

        JsonArray inputs = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        JsonArray matrices = new JsonArray();
        for (var value : inputs) {
            JsonObject input = value.getAsJsonObject();
            float partial = input.get("partial").getAsFloat();
            options.damageTiltStrength = input.get("strength").getAsDouble();
            var camera = new CameraRenderState();
            camera.entityRenderState = new CameraEntityRenderState();
            var entity = camera.entityRenderState;
            entity.isLiving = true;
            entity.hurtTime = input.get("hurt").getAsInt() - partial;
            entity.hurtDuration = 10;
            entity.hurtDir = input.get("direction").getAsFloat();
            entity.isDeadOrDying = !input.get("death").isJsonNull();
            if (entity.isDeadOrDying) entity.deathTime = input.get("death").getAsFloat() + partial;
            var pose = new PoseStack();
            bobHurt.invoke(renderer, camera, pose);
            JsonArray matrix = new JsonArray();
            for (float component : pose.last().pose().get(new float[16])) matrix.add(component);
            matrices.add(matrix);
        }
        JsonObject result = new JsonObject();
        result.addProperty("unlocated_angle", Mth.atan2(0.0, 0.0));
        result.add("matrices", matrices);
        JsonArray directions = new JsonArray();
        for (double[] offset : new double[][] {{0, 0}, {0.25, -0.3}, {-1, 0.5}, {0.001, 0.001}}) {
            for (float yaw : new float[] {-180, -30, 0, 45, 180}) {
                JsonArray row = new JsonArray();
                row.add(offset[0]); row.add(offset[1]); row.add(yaw);
                row.add((float)(Mth.atan2(offset[1], offset[0]) * 57.2957763671875 - yaw));
                directions.add(row);
            }
        }
        result.add("directions", directions);
        TestPlayer player = (TestPlayer) unsafe.allocateInstance(TestPlayer.class);
        JsonArray healthEvents = new JsonArray();
        player.hurtTo(20.0f);
        healthEvents.add(player.hurtTime);
        player.hurtTo(18.0f);
        healthEvents.add(player.hurtTime);
        player.hurtTime = 9;
        player.hurtTo(17.0f);
        healthEvents.add(player.hurtTime);
        player.hurtTime = 8;
        player.hurtTo(18.0f);
        healthEvents.add(player.hurtTime);
        player.animateHurt(37.0f);
        healthEvents.add(player.hurtTime);
        healthEvents.add(player.getHurtDir());
        result.add("health_events", healthEvents);
        Files.writeString(Path.of(args[1]), result.toString());
    }
}
