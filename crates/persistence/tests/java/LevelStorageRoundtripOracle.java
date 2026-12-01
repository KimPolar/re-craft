import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.storage.LevelStorageSource;

/** Exercise the vanilla world-directory storage API on a temporary world. */
public class LevelStorageRoundtripOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var root = Path.of(args[0]);
        var source = LevelStorageSource.createDefault(root);
        try (var access = source.validateAndCreateAccess("roundtrip")) {
            var summary = access.fixAndGetSummary();
            if (args.length > 1 && args[1].equals("verify-rust")) {
                var data = access.getUnfixedDataTag(false);
                if (summary == null || !summary.getLevelName().equals("Java 저장 월드")
                        || data.get("Time").asLong(-1) != 456L
                        || data.get("LastPlayed").asLong(-1) != 9876543210L
                        || data.get("future_data").get("marker").asLong(-1) != 123456789L) {
                    throw new AssertionError("Java could not reopen the Rust storage write");
                }
                System.out.println("LEVEL_STORAGE_RUST_WRITE_OK");
                return;
            }
            if (summary == null || !summary.getLevelName().equals("Original world")) {
                throw new AssertionError("Java could not read the original world summary");
            }
            var data = access.getUnfixedDataTag(false);
            if (data.get("DataVersion").asInt(-1) != 5023
                    || data.get("future_data").get("marker").asLong(-1) != 123456789L) {
                throw new AssertionError("original world data changed");
            }
            var changed = data.set("LevelName", data.createString("Java 저장 월드"))
                .set("LastPlayed", data.createLong(9876543210L));
            access.saveLevelData(changed);
            var reread = access.getUnfixedDataTag(false);
            if (!reread.get("LevelName").asString("").equals("Java 저장 월드")
                    || reread.get("LastPlayed").asLong(-1) != 9876543210L
                    || reread.get("future_data").get("marker").asLong(-1) != 123456789L
                    || !Files.isRegularFile(root.resolve("roundtrip/level.dat_old"))) {
                throw new AssertionError("Java storage write was not preserved");
            }
        }
        System.out.println("LEVEL_STORAGE_ROUNDTRIP_OK");
    }
}
