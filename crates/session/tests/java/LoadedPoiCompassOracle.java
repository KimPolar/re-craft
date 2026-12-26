import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtOps;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiRecord;
import net.minecraft.world.entity.ai.village.poi.PoiSection;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.state.BlockState;

public class LoadedPoiCompassOracle {
    private static JsonObject row(String name, JsonObject properties, BlockState state) {
        var position = new BlockPos(8, 2, 6);
        var lodestone = BuiltInRegistries.POINT_OF_INTEREST_TYPE.getOrThrow(PoiTypes.LODESTONE);
        var meeting = BuiltInRegistries.POINT_OF_INTEREST_TYPE.getOrThrow(PoiTypes.MEETING);
        var row = new JsonObject();
        row.addProperty("name", name);
        row.add("properties", properties);
        var expected = new JsonArray();
        for (int old = 0; old < 3; old++) {
            var records = old == 0 ? List.<PoiRecord.Packed>of()
                : List.of(new PoiRecord.Packed(position, old == 1 ? lodestone : meeting, 0));
            var section = new PoiSection.Packed(false, records).unpack(() -> {});
            var poi = PoiTypes.forState(state);
            section.refresh(add -> poi.ifPresent(type -> add.accept(position, type)));
            expected.add(section.exists(position, type -> type.is(PoiTypes.LODESTONE)));
        }
        row.add("expected", expected);
        return row;
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var rows = new JsonArray();
        for (var block : BuiltInRegistries.BLOCK) {
            for (var state : block.getStateDefinition().getPossibleStates()) {
                var properties = new JsonObject();
                state.getValues().forEach(value ->
                    properties.addProperty(value.property().getName(), value.valueName()));
                rows.add(row(BuiltInRegistries.BLOCK.getKey(block).toString(), properties, state));
            }
        }
        for (String color : new String[] {"white", "orange", "magenta", "light_blue", "yellow",
                "lime", "pink", "gray", "light_gray", "cyan", "purple", "blue", "brown",
                "green", "red", "black", "straw"}) {
            String name = "minecraft:" + color + "_bed";
            for (String part : new String[] {"", "head", "foot", "invalid"}) {
                for (boolean extra : new boolean[] {false, true}) {
                    var properties = new JsonObject();
                    var nbtProperties = new CompoundTag();
                    if (!part.isEmpty()) {
                        properties.addProperty("part", part);
                        nbtProperties.putString("part", part);
                    }
                    if (extra) {
                        properties.addProperty("occupied", "invalid");
                        properties.addProperty("unknown_property", "ignored");
                        nbtProperties.putString("occupied", "invalid");
                        nbtProperties.putString("unknown_property", "ignored");
                    }
                    var encoded = new CompoundTag();
                    encoded.putString("id", name);
                    encoded.put("properties", nbtProperties);
                    var decoded = BlockState.CODEC.parse(NbtOps.INSTANCE, encoded).getOrThrow();
                    rows.add(row(name, properties, decoded));
                }
            }
        }
        Files.writeString(Path.of(args[0]), new Gson().toJson(rows));
    }
}
