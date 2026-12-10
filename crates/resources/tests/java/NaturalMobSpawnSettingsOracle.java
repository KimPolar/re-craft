import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import java.nio.file.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributes;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.level.levelgen.LegacyRandomSource;

/** Compare real environment overlays, weighted entries, and spawn costs. */
public final class NaturalMobSpawnSettingsOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var item : cases) {
            var test = item.getAsJsonObject();
            var attribute = EnvironmentAttributes.NATURAL_MOB_SPAWNS;
            var settings = attribute.defaultValue();
            for (var layer : test.getAsJsonArray("layers")) {
                var map = EnvironmentAttributeMap.CODEC.parse(JsonOps.INSTANCE, layer).getOrThrow();
                settings = map.applyModifier(attribute, settings);
            }
            var categories = new JsonObject();
            for (var category : MobCategory.values()) {
                var random = new LegacyRandomSource(test.get("seed").getAsLong());
                var samples = new JsonArray();
                for (int i = 0; i < 12; i++) {
                    var selected = settings.getMobsToSpawn(category).getRandom(random);
                    if (selected.isEmpty()) samples.add(JsonNull.INSTANCE);
                    else {
                        var entry = selected.orElseThrow();
                        var sample = new JsonArray();
                        sample.add(BuiltInRegistries.ENTITY_TYPE.getKey(entry.type()).toString());
                        sample.add(entry.count().sample(random));
                        samples.add(sample);
                    }
                }
                var result = new JsonObject();
                result.addProperty("defined", settings.getMobsInCategory(category) != null);
                result.add("samples", samples);
                result.addProperty("next", random.nextInt());
                categories.add(category.getSerializedName(), result);
            }
            var costs = new JsonObject();
            for (var name : test.getAsJsonArray("cost_entities")) {
                var id = name.getAsString();
                var type = BuiltInRegistries.ENTITY_TYPE.getValue(Identifier.parse(id));
                var cost = settings.getMobSpawnCost(type);
                if (cost == null) costs.add(id, JsonNull.INSTANCE);
                else {
                    var values = new JsonArray();
                    values.add(Double.doubleToRawLongBits(cost.energyBudget()));
                    values.add(Double.doubleToRawLongBits(cost.charge()));
                    costs.add(id, values);
                }
            }
            var result = new JsonObject();
            result.add("categories", categories);
            result.add("costs", costs);
            output.add(result);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
