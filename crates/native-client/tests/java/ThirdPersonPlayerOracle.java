import java.lang.reflect.*;
import java.nio.file.*;
import com.google.gson.*;
import com.mojang.blaze3d.vertex.PoseStack;
import com.mojang.math.Axis;
import net.minecraft.client.model.geom.ModelPart;
import net.minecraft.client.model.geom.builders.*;
import net.minecraft.client.model.player.PlayerModel;
import net.minecraft.client.renderer.entity.state.AvatarRenderState;
import org.joml.Vector3f;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;

public class ThirdPersonPlayerOracle {
  public static void main(String[] args) throws Exception {
    SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
    Field cubesField = ModelPart.class.getDeclaredField("cubes"); cubesField.setAccessible(true);
    String[][] parts = {{"head","hat"},{"body","jacket"},{"right_arm","right_sleeve"},{"left_arm","left_sleeve"},{"right_leg","right_pants"},{"left_leg","left_pants"}};
    var input = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
    var output = new JsonArray();
    for (var item : input) {
      var row = item.getAsJsonObject();
      boolean slim = row.get("slim").getAsBoolean();
      var root = LayerDefinition.create(PlayerModel.createMesh(CubeDeformation.NONE, slim),64,64).bakeRoot();
      var model = new PlayerModel(root, slim);
      var state = new AvatarRenderState();
      state.speedValue=1.0f; state.ageScale=1.0f;
      state.walkAnimationPos=row.get("walk").getAsFloat();
      state.walkAnimationSpeed=row.get("speed").getAsFloat();
      state.ageInTicks=row.get("age").getAsFloat();
      state.xRot=-row.get("pitch").getAsFloat() * 57.295776f;
      state.yRot=0.0f; state.isCrouching=row.get("crouch").getAsBoolean();
      state.showHat=true; state.showJacket=true; state.showLeftPants=true; state.showRightPants=true;
      state.showLeftSleeve=true; state.showRightSleeve=true;
      model.setupAnim(state);
      var result = new JsonArray();
      for (boolean outer : new boolean[]{false,true}) for (String[] names : parts) {
        var node = root.getChild(names[0]);
        var pose = new PoseStack();
        pose.rotate(Axis.YP.rotation(-row.get("yaw").getAsFloat()));
        pose.scale(-1.0f,-1.0f,1.0f); pose.scale(0.9375f,0.9375f,0.9375f);
        pose.translate(0.0f,-1.501f,0.0f);
        node.translateAndRotate(pose);
        if (outer) { node=node.getChild(names[1]); node.translateAndRotate(pose); }
        var cubes = (java.util.List<ModelPart.Cube>) cubesField.get(node);
        for (var cube : cubes) for (var quad : cube.polygons) for (int i : new int[]{0,1,2,0,2,3}) {
          var v=quad.vertices()[i];
          var p=pose.last().pose().transformPosition(new Vector3f(v.x()/16.0f,v.y()/16.0f,v.z()/16.0f));
          var point=new JsonArray(); point.add(p.x()); point.add(p.y()); point.add(p.z());
          result.add(point);
        }
      }
      output.add(result);
    }
    Files.writeString(Path.of(args[1]),new Gson().toJson(output));
  }
}
