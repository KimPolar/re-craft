import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.Reader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Optional;
import net.minecraft.client.StringSplitter;
import net.minecraft.network.chat.FormattedText;
import net.minecraft.network.chat.Style;

public class PackDescriptionWrapOracle {
    public static void main(String[] args) throws Exception {
        JsonArray cases;
        try (Reader reader = Files.newBufferedReader(Path.of(args[0]), StandardCharsets.UTF_8)) {
            cases = JsonParser.parseReader(reader).getAsJsonArray();
        }
        var splitter = new StringSplitter((ch, style) ->
                (ch == ' ' ? 4 : 6) + (style.isBold() ? 1 : 0));
        var results = new JsonArray();
        for (var input : cases) {
            JsonObject entry = input.getAsJsonObject();
            var components = new ArrayList<FormattedText>();
            for (var part : entry.getAsJsonArray("spans")) {
                JsonObject span = part.getAsJsonObject();
                var style = Style.EMPTY.withColor(span.get("color").getAsInt())
                        .withBold(span.get("bold").getAsBoolean());
                components.add(FormattedText.of(span.get("text").getAsString(), style));
            }
            var lines = splitter.splitLines(FormattedText.composite(components),
                    entry.get("width").getAsInt(), Style.EMPTY);
            var result = new JsonArray();
            for (int i = 0; i < Math.min(2, lines.size()); i++) {
                var line = new JsonArray();
                lines.get(i).visit((style, text) -> {
                    var span = new JsonObject();
                    span.addProperty("text", text);
                    span.addProperty("bold", style.isBold());
                    span.addProperty("color", style.getColor().getValue());
                    line.add(span);
                    return Optional.empty();
                }, Style.EMPTY);
                result.add(line);
            }
            results.add(result);
        }
        Files.writeString(Path.of(args[1]), results.toString(), StandardCharsets.UTF_8);
    }
}
