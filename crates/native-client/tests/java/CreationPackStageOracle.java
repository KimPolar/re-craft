import java.nio.file.Path;
import java.util.List;
import com.google.gson.JsonParser;
import net.minecraft.SharedConstants;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.world.level.WorldDataConfiguration;
import net.minecraft.world.level.validation.DirectoryValidator;

public class CreationPackStageOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var world = Path.of(args[0]);
        var root = NbtIo.readCompressed(world.resolve("level.dat"), NbtAccounter.unlimitedHeap());
        var data = root.getCompoundOrEmpty("Data");
        var config = WorldDataConfiguration.CODEC.parse(NbtOps.INSTANCE, data).getOrThrow();
        if (!config.dataPacks().getEnabled().equals(List.of("vanilla", "file/active")))
            throw new AssertionError("enabled data packs differ: " + config.dataPacks().getEnabled());
        if (!config.dataPacks().getDisabled().equals(List.of("file/disabled")))
            throw new AssertionError("disabled data packs differ: " + config.dataPacks().getDisabled());
        var repository = ServerPacksSource.createPackRepository(
            world.resolve("datapacks"), new DirectoryValidator(path -> false));
        MinecraftServer.configurePackRepository(repository, config, false, false);
        var selected = repository.getSelectedPacks().stream().map(pack -> pack.getId()).toList();
        if (!selected.equals(config.dataPacks().getEnabled()))
            throw new AssertionError("loaded data packs differ: " + selected);
        try (var resources = new MultiPackResourceManager(PackType.SERVER_DATA, repository.openAllSelected())) {
            var marker = resources.getResource(Identifier.parse("example:marker/value.json")).orElseThrow();
            var markerJson = JsonParser.parseString(marker.readAllAsString()).getAsJsonObject();
            if (!markerJson.get("value").getAsString().equals("captured"))
                throw new AssertionError("selected pack was not preserved");
            if (resources.getResource(Identifier.parse("example:marker/disabled.json")).isPresent())
                throw new AssertionError("disabled pack was loaded");
            var preset = resources.getResource(Identifier.parse("example:worldgen/world_preset/compact.json")).orElseThrow();
            var json = JsonParser.parseString(preset.readAllAsString()).getAsJsonObject();
            var noise = json.getAsJsonObject("dimensions").getAsJsonObject("minecraft:overworld")
                .getAsJsonObject("generator").getAsJsonObject("settings").getAsJsonObject("noise");
            if (noise.get("height").getAsInt() != 16)
                throw new AssertionError("custom world preset was not preserved");
        }
        System.out.println("CREATION_PACK_STAGE_OK");
    }
}
