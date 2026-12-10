import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.mojang.serialization.JsonOps;
import java.lang.reflect.Proxy;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.LevelAccessor;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.WorldGenerationContext;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.presets.WorldPresets;

public class HeightRangeOracle {
    static JsonObject anchor(int kind, int value) {
        var result = new JsonObject();
        result.addProperty(new String[]{"absolute", "above_bottom", "below_top", "relative_to_sea_level"}[kind], value);
        return result;
    }

    static LevelAccessor level(int[] context) {
        return (LevelAccessor) Proxy.newProxyInstance(LevelAccessor.class.getClassLoader(),
            new Class[]{LevelAccessor.class}, (object, method, args) -> switch (method.getName()) {
                case "getMinY" -> context[0];
                case "getHeight" -> context[1];
                case "getSeaLevel" -> context[2];
                default -> throw new UnsupportedOperationException(method.toString());
            });
    }

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var generator = WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup())
            .get(LevelStem.NETHER).orElseThrow().generator();
        var generated = new WorldGenerationContext(generator, LevelHeightAccessor.create(0, 256));
        out.printf("G %d %d %d%n", generated.getMinGenY(), generated.getGenDepth(), generated.seaLevel());
        int[][] contexts = {{-64,384,63}, {0,128,32}, {-100,80,-5}};
        int[] values = {-3,0,7};
        int[] heights = {-100,-65,-64,0,31,32,63,64,127,128,255,320};
        for (int minKind = 0; minKind < 4; minKind++) for (int minValue : values)
            for (int maxKind = 0; maxKind < 4; maxKind++) for (int maxValue : values) {
                var json = new JsonObject();
                json.addProperty("type", "minecraft:height_range");
                json.add("min_inclusive", anchor(minKind, minValue));
                json.add("max_inclusive", anchor(maxKind, maxValue));
                var ignoredOffset = new JsonArray(); ignoredOffset.add(99); ignoredOffset.add(99); ignoredOffset.add(99);
                json.add("offset", ignoredOffset);
                var predicate = BlockPredicate.CODEC.parse(JsonOps.INSTANCE, json).getOrThrow();
                var copy = BlockPredicate.CODEC.parse(JsonOps.INSTANCE, json).getOrThrow();
                if (!predicate.equals(copy)) throw new AssertionError("height range equality differs");
                for (int context = 0; context < contexts.length; context++) for (int y : heights) {
                    boolean result = predicate.test(level(contexts[context]), new BlockPos(5, y, 9));
                    out.printf("C %d %d %d %d %d %d %s%n", minKind, minValue, maxKind, maxValue, context, y, result);
                }
            }
    }
}
