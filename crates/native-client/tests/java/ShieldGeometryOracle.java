import com.google.gson.*;
import com.mojang.blaze3d.vertex.*;
import java.nio.file.*;
import net.minecraft.client.model.geom.ModelPart;
import net.minecraft.client.model.object.equipment.ShieldModel;
import net.minecraft.client.resources.model.cuboid.ItemTransform;
import org.joml.Vector3f;

public class ShieldGeometryOracle {
  static class Sink implements VertexConsumer {
    JsonArray vertices = new JsonArray();
    JsonObject current;
    public VertexConsumer addVertex(float x, float y, float z) {
      current = new JsonObject();
      current.add("position", new Gson().toJsonTree(new float[]{x, y, z}));
      vertices.add(current);
      return this;
    }
    public VertexConsumer setColor(int r, int g, int b, int a) { return this; }
    public VertexConsumer setColor(int color) { return this; }
    public VertexConsumer setUv(float u, float v) {
      current.add("uv", new Gson().toJsonTree(new float[]{u, v}));
      return this;
    }
    public VertexConsumer setUv1(int a, int b) { return this; }
    public VertexConsumer setUv2(int a, int b) { return this; }
    public VertexConsumer setUv3(float a, float b) { return this; }
    public VertexConsumer setNormal(float x, float y, float z) {
      current.add("normal", new Gson().toJsonTree(new float[]{x, y, z}));
      return this;
    }
    public VertexConsumer setLineWidth(float width) { return this; }
  }

  static JsonArray render(boolean gui) {
    var pose = new PoseStack();
    if (gui) {
      new ItemTransform(new Vector3f(15, -25, -5), new Vector3f(2f / 16, 3f / 16, 0),
          new Vector3f(.65f, .65f, .65f)).apply(false, pose.last());
    }
    pose.scale(1, -1, -1);
    ModelPart root = ShieldModel.createLayer().bakeRoot();
    var sink = new Sink();
    root.getChild("plate").render(pose, sink, 0, 0);
    root.getChild("handle").render(pose, sink, 0, 0);
    return sink.vertices;
  }

  public static void main(String[] args) throws Exception {
    var out = new JsonObject();
    out.add("local", render(false));
    out.add("gui", render(true));
    Files.writeString(Path.of(args[0]), out.toString());
  }
}
