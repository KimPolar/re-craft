import com.google.gson.JsonArray;
import com.google.gson.JsonParser;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.lang.reflect.Proxy;
import java.util.Locale;
import net.minecraft.client.gui.screens.packs.PackSelectionModel;
import net.minecraft.client.gui.screens.packs.PackSelectionScreen;
import net.minecraft.network.chat.Component;

public class PackSearchOracle {
    public static void main(String[] args) throws Exception {
        JsonArray input;
        try (var reader = Files.newBufferedReader(Path.of(args[0]), StandardCharsets.UTF_8)) {
            input = JsonParser.parseReader(reader).getAsJsonArray();
        }
        var filter = PackSelectionScreen.class.getDeclaredMethod("lambda$filterEntries$0",
                String.class, String.class, PackSelectionModel.Entry.class);
        filter.setAccessible(true);
        var output = new JsonArray();
        for (var value : input) {
            var sample = value.getAsJsonObject();
            var entry = (PackSelectionModel.Entry) Proxy.newProxyInstance(
                    PackSelectionModel.Entry.class.getClassLoader(),
                    new Class<?>[]{PackSelectionModel.Entry.class},
                    (proxy, method, arguments) -> switch (method.getName()) {
                        case "getId" -> sample.get("id").getAsString();
                        case "getTitle" -> Component.literal(sample.get("title").getAsString());
                        case "getDescription" -> Component.literal(sample.get("description").getAsString());
                        default -> throw new AssertionError(method);
                    });
            String query = sample.get("query").getAsString();
            output.add((boolean) filter.invoke(null, query, query.toLowerCase(Locale.ROOT), entry));
        }
        Files.writeString(Path.of(args[1]), output.toString(), StandardCharsets.UTF_8);
    }
}
