import com.google.gson.JsonParser;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Map;
import java.util.stream.Collectors;
import net.minecraft.SharedConstants;
import net.minecraft.locale.Language;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.gamerules.GameRule;
import net.minecraft.world.level.gamerules.GameRules;

public class GameRulesLabelsOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var language = Language.getInstance();
        Map<String, GameRule<?>> rules = new GameRules(FeatureFlags.REGISTRY.allFlags()).availableRules()
            .collect(Collectors.toMap(GameRule::id, rule -> rule));
        var entries = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        for (var value : entries) {
            var item = value.getAsJsonObject();
            var id = item.get("id").getAsString();
            var rule = rules.remove(id);
            if (rule == null) throw new AssertionError("unknown rule: " + id);
            var title = rule.getDescriptionId();
            var description = title + ".description";
            var expectedDescription = language.has(description) ? language.getOrDefault(description) : "";
            if (!item.get("name").getAsString().equals(language.getOrDefault(title)) ||
                !item.get("category").getAsString().equals(rule.category().label().getString()) ||
                !item.get("description").getAsString().equals(expectedDescription))
                throw new AssertionError("wrong translated labels for: " + id + " " + item);
        }
        if (!rules.isEmpty()) throw new AssertionError("rules not compared: " + rules.keySet());
    }
}
