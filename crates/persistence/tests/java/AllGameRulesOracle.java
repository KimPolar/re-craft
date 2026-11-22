import com.google.gson.JsonParser;
import com.mojang.brigadier.arguments.IntegerArgumentType;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Map;
import java.util.stream.Collectors;
import net.minecraft.SharedConstants;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.gamerules.GameRule;
import net.minecraft.world.level.gamerules.GameRuleMap;
import net.minecraft.world.level.gamerules.GameRules;

public class AllGameRulesOracle {
    @SuppressWarnings({"rawtypes", "unchecked"})
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var allRules = new GameRules(FeatureFlags.REGISTRY.allFlags());
        Map<String, GameRule<?>> definitions = allRules.availableRules()
            .collect(Collectors.toMap(GameRule::id, rule -> rule));
        var expected = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        if (definitions.size() != expected.size()) throw new AssertionError("game rule count changed");
        var nbt = NbtIo.read(Path.of(args[1])).get("data");
        var saved = GameRuleMap.CODEC.parse(NbtOps.INSTANCE, nbt).getOrThrow();
        if (saved.size() != definitions.size()) throw new AssertionError("saved rules are missing");
        for (var item : expected) {
            var entry = item.getAsJsonObject();
            var name = entry.get("name").getAsString();
            var rule = definitions.remove(name);
            if (rule == null) throw new AssertionError("unknown rule: " + name);
            if (!rule.category().id().toString().equals("minecraft:" + entry.get("category").getAsString()))
                throw new AssertionError("wrong category: " + name);
            if (!rule.getDescriptionId().equals("gamerule.minecraft." + name))
                throw new AssertionError("wrong translation key: " + name);
            var required = FeatureFlags.REGISTRY.toNames(rule.requiredFeatures());
            var feature = entry.get("feature");
            if (feature.isJsonNull() ? !required.isEmpty()
                : required.size() != 1 || !required.iterator().next().toString().equals(feature.getAsString()))
                throw new AssertionError("wrong required feature: " + name);
            Object value = saved.get((GameRule)rule);
            if (entry.get("kind").getAsString().equals("boolean")) {
                if (!(rule.defaultValue() instanceof Boolean def) ||
                    def != entry.get("default").getAsBoolean() ||
                    !value.equals(entry.get("changed").getAsBoolean()))
                    throw new AssertionError("wrong boolean rule: " + name);
            } else {
                if (!(rule.defaultValue() instanceof Integer def) ||
                    !(rule.argument() instanceof IntegerArgumentType argument) ||
                    def != entry.get("default").getAsInt() ||
                    argument.getMinimum() != entry.get("min").getAsInt() ||
                    argument.getMaximum() != entry.get("max").getAsInt() ||
                    !value.equals(entry.get("changed").getAsInt()))
                    throw new AssertionError("wrong integer rule: " + name);
                for (var example : entry.getAsJsonArray("examples")) {
                    var test = example.getAsJsonObject();
                    var parsed = rule.deserialize(test.get("text").getAsString());
                    var expectedValue = test.get("value");
                    if (expectedValue.isJsonNull() ? parsed.isSuccess()
                        : !parsed.isSuccess() || !parsed.getOrThrow().equals(expectedValue.getAsInt()))
                        throw new AssertionError("wrong input for " + name + ": " + test);
                }
            }
        }
        if (!definitions.isEmpty()) throw new AssertionError("unexamined rules remain");
        if (!nbt.equals(GameRuleMap.CODEC.encodeStart(NbtOps.INSTANCE, saved).getOrThrow()))
            throw new AssertionError("game rules changed on Java round-trip");
    }
}
