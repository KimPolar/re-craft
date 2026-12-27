import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.client.gui.screens.ChatScreen;

// Exercise the installed client's submit normalization without opening a window.
public final class ChatNormalizeOracle {
    private static void compare(ChatScreen screen, JsonArray rows, String input) {
        JsonObject row = new JsonObject();
        row.addProperty("input", input);
        row.addProperty("normalized", screen.normalizeChatMessage(input));
        rows.add(row);
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        Field field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var screen = (ChatScreen) unsafe.allocateInstance(ChatScreen.class);
        JsonArray rows = new JsonArray();
        for (int code = 0; code <= Character.MAX_CODE_POINT; code++) {
            if (code >= 0xD800 && code <= 0xDFFF) continue;
            if (!(Character.isWhitespace(code) || Character.isSpaceChar(code)
                    || code <= 0x20 || code == 0x85 || code == 0x200B
                    || code == 0x2060 || code == 0xFEFF)) continue;
            String separator = new String(Character.toChars(code));
            compare(screen, rows, "가" + separator + "나");
            compare(screen, rows, "가" + separator + separator + "나");
            compare(screen, rows, separator + "가" + separator);
            compare(screen, rows, "가 \u00a0" + separator + " 나");
        }
        for (String text : new String[] {
                "", "   ", "  hello   world  ", "/say 가\u00a0\u00a0나",
                "\u00a0가\u00a0", "가\u2007\u202F나", "😀 한글 😀"}) {
            compare(screen, rows, text);
        }
        Files.writeString(Path.of(args[0]), rows.toString());
    }
}
