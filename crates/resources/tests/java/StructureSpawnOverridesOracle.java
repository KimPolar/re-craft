import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import java.nio.file.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.levelgen.structure.StructureSpawnOverride;

public final class StructureSpawnOverridesOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var element : cases) {
            var test = element.getAsJsonObject();
            var categories = new JsonObject();
            for (var entry : test.getAsJsonObject("overrides").entrySet()) {
                var override = StructureSpawnOverride.CODEC.parse(JsonOps.INSTANCE, entry.getValue()).getOrThrow();
                var random = new LegacyRandomSource(test.get("seed").getAsLong());
                var samples = new JsonArray();
                for (int i = 0; i < 12; i++) {
                    var selected = override.spawns().getRandom(random);
                    if (selected.isEmpty()) {
                        samples.add(JsonNull.INSTANCE);
                    } else {
                        var spawn = selected.orElseThrow();
                        var sample = new JsonArray();
                        sample.add(BuiltInRegistries.ENTITY_TYPE.getKey(spawn.type()).toString());
                        sample.add(spawn.count().sample(random));
                        samples.add(sample);
                    }
                }
                var result = new JsonObject();
                result.addProperty("bounds", override.boundingBox().getSerializedName());
                result.add("samples", samples);
                result.addProperty("next", random.nextInt());
                categories.add(entry.getKey(), result);
            }
            output.add(categories);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
