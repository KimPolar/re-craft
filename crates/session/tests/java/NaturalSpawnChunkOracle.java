import com.google.gson.*;
import it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap;
import java.nio.file.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.*;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.util.random.WeightedList;
import net.minecraft.util.valueproviders.*;
import net.minecraft.core.Holder;

/** Runs the real 26.3 NaturalSpawner.spawnForChunk with controlled world state. */
public final class NaturalSpawnChunkOracle {
    static class World extends NaturalSpawnAttemptOracle.ProbeLevel {
        EnvironmentAttributeSystem attributes;
        World() { super(); }
        @Override public int getMinY() { return config.get("min_y").getAsInt(); }
        @Override public EnvironmentAttributeSystem environmentAttributes() {
            events.add("K");
            return attributes;
        }
    }

    static class Chunk extends NaturalSpawnAttemptOracle.ProbeChunk {
        Chunk() { super(); }
        @Override public int getHeight(Heightmap.Types type, int x, int z) {
            level.events.add("H:" + x + "," + z);
            int height = level.config.get("height").getAsInt();
            return level.config.get("vary_height").getAsBoolean()
                ? height + Math.floorMod(x, 3) + Math.floorMod(z, 5) : height;
        }
    }

    static class Caps extends LocalMobCapCalculator {
        World world;
        int added;
        Caps(World world) { super(null); this.world = world; }
        @Override public boolean canSpawn(MobCategory category, ChunkPos chunk) {
            String name = category.name().toLowerCase(Locale.ROOT);
            world.events.add("Q:" + name);
            boolean allowed = false;
            for (var value : world.config.getAsJsonArray("allowed"))
                if (value.getAsString().equals(name)) allowed = true;
            int max = world.config.get("max_total").getAsInt();
            return allowed && (max < 0 || added < max);
        }
        @Override public void addMob(ChunkPos chunk, MobCategory category) {
            added++;
            world.events.add("D");
            if (world.config.get("draw_after").getAsBoolean()) world.drawRandom();
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        NaturalSpawnAttemptOracle.unsafe = unsafe;
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var factoryField = EntityType.class.getDeclaredField("factory");
        var placementField = SpawnPlacements.class.getDeclaredField("DATA_BY_TYPE");
        placementField.setAccessible(true);
        ((Map<?, ?>) placementField.get(null)).remove(EntityTypes.PIG);
        var constructor = NaturalSpawner.SpawnState.class.getDeclaredConstructor(
            int.class, Object2IntOpenHashMap.class, PotentialCalculator.class, LocalMobCapCalculator.class);
        constructor.setAccessible(true);
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var item : cases) {
            var config = item.getAsJsonObject();
            var world = (World) unsafe.allocateInstance(World.class);
            world.config = config;
            world.events = new ArrayList<>();
            world.attributes = EnvironmentAttributeSystem.builder().build();
            world.biome = Holder.direct(new Biome.BiomeBuilder()
                .temperature(0.8f).downfall(0.4f).hasPrecipitation(true)
                .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
                .generationSettings(BiomeGenerationSettings.EMPTY).build());
            world.player = (NaturalSpawnAttemptOracle.ProbePlayer)
                unsafe.allocateInstance(NaturalSpawnAttemptOracle.ProbePlayer.class);
            world.player.level = world;
            world.cache = (NaturalSpawnAttemptOracle.ProbeCache)
                unsafe.allocateInstance(NaturalSpawnAttemptOracle.ProbeCache.class);
            world.cache.generator = (NaturalSpawnAttemptOracle.ProbeGenerator)
                unsafe.allocateInstance(NaturalSpawnAttemptOracle.ProbeGenerator.class);
            world.cache.generator.level = world;
            EntityType.EntityFactory<Pig> factory = (entityType, level) -> {
                world.events.add("E");
                if (config.get("draw_create").getAsBoolean()) world.drawRandom();
                if (!config.get("create").getAsBoolean()) return null;
                try {
                    var mob = (NaturalSpawnAttemptOracle.ProbeMob)
                        unsafe.allocateInstance(NaturalSpawnAttemptOracle.ProbeMob.class);
                    mob.probeLevel = world;
                    mob.probeType = entityType;
                    return mob;
                } catch (InstantiationException error) { throw new RuntimeException(error); }
            };
            unsafe.putObject(EntityTypes.PIG, unsafe.objectFieldOffset(factoryField), factory);
            var count = config.getAsJsonObject("count");
            IntProvider provider = count.has("constant") ? ConstantInt.of(count.get("constant").getAsInt())
                : UniformInt.of(count.get("min").getAsInt(), count.get("max").getAsInt());
            var entry = new MobSpawnSettings.SpawnerData(EntityTypes.PIG, provider);
            world.cache.generator.spawns = config.get("empty").getAsBoolean()
                ? WeightedList.of() : WeightedList.<MobSpawnSettings.SpawnerData>builder().add(entry, 1).build();
            var chunk = (Chunk) unsafe.allocateInstance(Chunk.class);
            chunk.level = world;
            var source = config.getAsJsonArray("source");
            chunk.source = new ChunkPos(source.get(0).getAsInt(), source.get(1).getAsInt());
            var random = new LegacyRandomSource(config.get("seed").getAsLong());
            randomField.set(world, random);
            var state = constructor.newInstance(289, new Object2IntOpenHashMap<MobCategory>(),
                new PotentialCalculator(), new Caps(world));
            var categories = new ArrayList<MobCategory>();
            for (var category : config.getAsJsonArray("categories"))
                categories.add(MobCategory.valueOf(category.getAsString().toUpperCase(Locale.ROOT)));
            NaturalSpawner.spawnForChunk(world, chunk, state, categories);
            var result = new JsonObject();
            var events = new JsonArray();
            for (var event : world.events) events.add(event);
            result.add("events", events);
            result.addProperty("next", random.nextInt());
            output.add(result);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
