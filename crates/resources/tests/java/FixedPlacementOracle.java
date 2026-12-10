import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.Feature;
import net.minecraft.world.level.levelgen.placement.CountPlacement;
import net.minecraft.world.level.levelgen.placement.FeaturePlacer;
import net.minecraft.world.level.levelgen.placement.FixedPlacement;
import net.minecraft.world.level.levelgen.placement.InSquarePlacement;
import net.minecraft.world.level.levelgen.placement.PlacedFeature;
import net.minecraft.world.level.levelgen.placement.PlacementModifier;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import com.mojang.serialization.MapCodec;

public class FixedPlacementOracle {
    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var generator = WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup())
            .get(LevelStem.END).orElseThrow().generator();
        var level = (WorldGenLevel) java.lang.reflect.Proxy.newProxyInstance(
            WorldGenLevel.class.getClassLoader(), new Class[]{WorldGenLevel.class},
            (object, method, arguments) -> switch (method.getName()) {
                case "getMinY" -> 0;
                case "getHeight" -> 256;
                default -> throw new UnsupportedOperationException(method.toString());
            });
        var fixed = FixedPlacement.of(
            new BlockPos(-17, 49, -1), new BlockPos(-16, 5, -16),
            new BlockPos(-1, 9, -1), new BlockPos(0, 10, 0),
            new BlockPos(15, 20, 15), new BlockPos(16, 11, 16),
            new BlockPos(100, 49, 0), new BlockPos(100, 49, 0),
            new BlockPos(101, 50, 1),
            new BlockPos(Integer.MIN_VALUE, 5, Integer.MAX_VALUE),
            new BlockPos(Integer.MAX_VALUE, 6, Integer.MIN_VALUE));
        var origins = List.of(
            new BlockPos(-17, 0, -1), new BlockPos(-16, 0, -16),
            new BlockPos(-1, 0, -1), new BlockPos(0, 0, 0),
            new BlockPos(15, 0, 15), new BlockPos(16, 0, 16),
            new BlockPos(100, 0, 0), new BlockPos(-20, 0, 60),
            new BlockPos(Integer.MIN_VALUE, 0, Integer.MAX_VALUE),
            new BlockPos(Integer.MAX_VALUE, 0, Integer.MIN_VALUE));
        for (int origin = 0; origin < origins.size(); origin++)
            for (int pipeline = 0; pipeline < 6; pipeline++)
                for (long seed : new long[]{-1, 0, 42}) {
                    var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                    var events = new ArrayList<String>();
                    Feature feature = new Feature() {
                        public MapCodec<? extends Feature> codec() { return null; }
                        public boolean place(WorldGenLevel level, ChunkGenerator generator,
                                             RandomSource rng, BlockPos pos) {
                            events.add(pos.getX() + " " + pos.getY() + " " + pos.getZ()
                                + " " + rng.nextInt(101));
                            return true;
                        }
                    };
                    var modifiers = new ArrayList<PlacementModifier>();
                    if (pipeline == 2) modifiers.add(CountPlacement.of(2));
                    if (pipeline == 3) modifiers.add(InSquarePlacement.spread());
                    modifiers.add(fixed);
                    if (pipeline == 1) modifiers.add(InSquarePlacement.spread());
                    if (pipeline == 4) {
                        modifiers.add(CountPlacement.of(2));
                        modifiers.add(InSquarePlacement.spread());
                    }
                    if (pipeline == 5) modifiers.add(fixed);
                    var placed = new PlacedFeature(Holder.direct(feature), modifiers);
                    boolean result = new FeaturePlacer(level, generator).place(placed, random, origins.get(origin));
                    out.printf("C %d %d %d %s %d%n", origin, pipeline, seed, result, random.nextLong());
                    for (var event : events) out.println("P " + event);
                }
    }
}
