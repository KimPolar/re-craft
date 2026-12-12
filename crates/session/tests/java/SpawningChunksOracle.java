import com.google.gson.*;
import it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.*;
import net.minecraft.util.Util;
import net.minecraft.util.random.WeightedList;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.*;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.levelgen.LegacyRandomSource;

/** Calls the real 26.3 tickSpawningChunk after Java's spawning-chunk shuffle. */
public final class SpawningChunksOracle {
    static class World extends NaturalSpawnChunkOracle.World {
        boolean phaseQuery;
        List<Chunk> original;
        World() { super(); }
        int index(ChunkPos pos) {
            for (var chunk : original) if (chunk.source.equals(pos)) return chunk.index;
            throw new AssertionError("unknown spawning chunk " + pos);
        }
        @Override public void tickThunder(LevelChunk chunk) {
            events.add("T:" + index(chunk.getPos()));
            if (config.get("phase_thunder_draw").getAsBoolean()) random.nextInt();
        }
        @Override public boolean canSpawnEntitiesInChunk(ChunkPos pos) {
            if (!phaseQuery) return super.canSpawnEntitiesInChunk(pos);
            phaseQuery = false;
            events.add("C:" + pos.x() + "," + pos.z());
            return (config.get("phase_spawnable").getAsInt() & (1 << index(pos))) != 0;
        }
    }

    static class Chunk extends NaturalSpawnChunkOracle.Chunk {
        int index;
        Chunk() { super(); }
        @Override public void incrementInhabitedTime() {
            level.events.add("V:" + index);
            super.incrementInhabitedTime();
        }
    }

    static class Distance extends DistanceManager {
        World world;
        Distance() { super((TicketStorage) null, (Executor) null, (Executor) null); }
        @Override protected boolean isChunkToRemove(long pos) { return false; }
        @Override protected ChunkHolder getChunk(long pos) { return null; }
        @Override protected ChunkHolder updateChunkScheduling(long pos, int level, ChunkHolder holder, int oldLevel) { return null; }
        @Override public boolean inEntityTickingRange(long packed) {
            for (var chunk : world.original) {
                if (chunk.source.pack() == packed)
                    return (world.config.get("phase_ticking").getAsInt() & (1 << chunk.index)) != 0;
            }
            throw new AssertionError("unknown ticking chunk");
        }
    }

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        var field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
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
        var tickChunk = ServerChunkCache.class.getDeclaredMethod(
            "tickSpawningChunk", LevelChunk.class, List.class, NaturalSpawner.SpawnState.class);
        tickChunk.setAccessible(true);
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
            world.original = new ArrayList<>();
            var sources = config.getAsJsonArray("phase_chunks");
            for (int i = 0; i < sources.size(); i++) {
                var chunk = (Chunk) unsafe.allocateInstance(Chunk.class);
                chunk.level = world;
                chunk.index = i;
                var position = sources.get(i).getAsJsonArray();
                chunk.source = new ChunkPos(position.get(0).getAsInt(), position.get(1).getAsInt());
                world.original.add(chunk);
            }
            var random = new LegacyRandomSource(config.get("seed").getAsLong());
            randomField.set(world, random);
            var state = constructor.newInstance(289, new Object2IntOpenHashMap<MobCategory>(),
                new PotentialCalculator(), new NaturalSpawnChunkOracle.Caps(world));
            var distance = (Distance) unsafe.allocateInstance(Distance.class);
            distance.world = world;
            var cache = (ServerChunkCache) unsafe.allocateInstance(ServerChunkCache.class);
            set(ServerChunkCache.class, cache, "level", world);
            set(ServerChunkCache.class, cache, "distanceManager", distance);
            var categories = new ArrayList<MobCategory>();
            for (var category : config.getAsJsonArray("categories"))
                categories.add(MobCategory.valueOf(category.getAsString().toUpperCase(Locale.ROOT)));
            var chunks = new ArrayList<>(world.original);
            Util.shuffle(chunks, random);
            for (var chunk : chunks) {
                world.phaseQuery = true;
                tickChunk.invoke(cache, chunk, categories, state);
            }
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
