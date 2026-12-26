import java.nio.file.*;
import com.google.gson.*;
import net.minecraft.util.Mth;
import net.minecraft.world.entity.WalkAnimationState;

public class LimbAnimationOracle {
  public static void main(String[] args) throws Exception {
    var input = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
    var result = new JsonArray();
    var state = new WalkAnimationState();
    for (var item : input) {
      var row = item.getAsJsonObject();
      var movement = row.getAsJsonArray("movement");
      float length = (float) Mth.length(movement.get(0).getAsDouble(), 0.0, movement.get(1).getAsDouble());
      state.update(Math.min(length * 4.0f, 1.0f), 0.4f, 1.0f);
      for (var value : row.getAsJsonArray("partials")) {
        float partial = value.getAsFloat();
        var sample = new JsonArray();
        sample.add(state.position(partial)); sample.add(state.speed(partial));
        result.add(sample);
      }
    }
    Files.writeString(Path.of(args[1]), new Gson().toJson(result));
  }
}
