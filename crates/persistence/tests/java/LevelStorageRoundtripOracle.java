import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.UUID;
import com.mojang.authlib.GameProfile;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.players.NameAndId;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.world.level.storage.TagValueInput;

/** Exercise the vanilla world-directory storage API on a temporary world. */
public class LevelStorageRoundtripOracle {
    static RegistryAccess registry;
    static class TestLevel extends ClientLevel {
        TestLevel() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public int getNextEntityId() { return 1; }
        @Override public RegistryAccess registryAccess() { return registry; }
    }
    static class TestPlayer extends Player {
        TestPlayer(Level level, UUID id) { super(level, new GameProfile(id, "ReCraftTest")); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public RegistryAccess registryAccess() { return registry; }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var items = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(items)) pending.apply();
        registry = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        var root = Path.of(args[0]);
        var source = LevelStorageSource.createDefault(root);
        try (var access = source.validateAndCreateAccess("roundtrip")) {
            var summary = access.fixAndGetSummary();
            if (args.length > 1 && args[1].equals("verify-rust-player")) {
                var id = new UUID(0x0000000100000002L, 0x0000000300000004L);
                var player = access.createPlayerStorage()
                    .load(new NameAndId(id, "ReCraftTest")).orElseThrow();
                var position = player.getListOrEmpty("Pos");
                if (summary == null || !summary.getLevelName().equals("Java 저장 월드")
                        || !Arrays.equals(player.getIntArray("UUID").orElseThrow(), new int[] {1, 2, 3, 4})
                        || player.getIntOr("XpSeed", -1) != 55
                        || player.getCompoundOrEmpty("future_player").getLongOr("marker", -1) != 7123456789L
                        || position.size() != 3 || position.getDoubleOr(0, Double.NaN) != 14.5
                        || position.getDoubleOr(1, Double.NaN) != 72.0
                        || position.getDoubleOr(2, Double.NaN) != -17.5) {
                    throw new AssertionError("Java could not reopen the Rust player update");
                }
                System.out.println("PLAYER_STORAGE_RUST_UPDATE_OK");
                return;
            }
            if (args.length > 1 && args[1].equals("verify-rust")) {
                var data = access.getUnfixedDataTag(false);
                if (summary == null || !summary.getLevelName().equals("Java 저장 월드")
                        || data.get("Time").asLong(-1) != 456L
                        || data.get("LastPlayed").asLong(-1) != 9876543210L
                        || data.get("future_data").get("marker").asLong(-1) != 123456789L) {
                    throw new AssertionError("Java could not reopen the Rust storage write");
                }
                var words = new int[] {1, 2, 3, 4};
                var level = (CompoundTag) data.getValue();
                if (!Arrays.equals(level.getIntArray("singleplayer_uuid").orElseThrow(), words)) {
                    throw new AssertionError("singleplayer identity was not retained");
                }
                var id = new UUID(0x0000000100000002L, 0x0000000300000004L);
                var player = access.createPlayerStorage()
                    .load(new NameAndId(id, "ReCraftTest")).orElseThrow();
                var position = player.getListOrEmpty("Pos");
                if (!Arrays.equals(player.getIntArray("UUID").orElseThrow(), words)
                        || player.getIntOr("DataVersion", -1) != 5023
                        || player.getIntOr("XpSeed", -1) != 55
                        || !player.getStringOr("Dimension", "").equals("minecraft:overworld")
                        || position.size() != 3 || position.getDoubleOr(0, Double.NaN) != 12.5
                        || position.getDoubleOr(1, Double.NaN) != 72.0
                        || position.getDoubleOr(2, Double.NaN) != -17.5) {
                    throw new AssertionError("Java player storage did not preserve the Rust player");
                }
                var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
                field.setAccessible(true);
                var levelInstance = (TestLevel) ((sun.misc.Unsafe) field.get(null))
                    .allocateInstance(TestLevel.class);
                var playerInstance = new TestPlayer(levelInstance, id);
                playerInstance.load(TagValueInput.create(ProblemReporter.DISCARDING, registry, player));
                playerInstance.setPos(13.5, 72.0, -17.5);
                var storage = access.createPlayerStorage();
                storage.save(playerInstance);
                var rewritten = storage.load(new NameAndId(id, "ReCraftTest")).orElseThrow();
                var rewrittenPosition = rewritten.getListOrEmpty("Pos");
                if (rewrittenPosition.size() != 3 || rewrittenPosition.getDoubleOr(0, Double.NaN) != 13.5
                        || !Files.isRegularFile(root.resolve("roundtrip/players/data/" + id + ".dat_old"))) {
                    throw new AssertionError("Java player storage did not save the changed player");
                }
                // Simulate an external extension after Java's ordinary player save.
                var playerPath = root.resolve("roundtrip/players/data/" + id + ".dat");
                var extended = NbtIo.readCompressed(playerPath, NbtAccounter.unlimitedHeap());
                var future = new CompoundTag();
                future.putLong("marker", 7123456789L);
                future.putString("note", "확장 데이터");
                extended.put("future_player", future);
                NbtIo.writeCompressed(extended, playerPath);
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
