import com.google.gson.*;
import java.nio.file.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.random.WeightedList;
import net.minecraft.util.valueproviders.ConstantInt;
import net.minecraft.util.valueproviders.IntProvider;
import net.minecraft.util.valueproviders.UniformInt;
import net.minecraft.world.DifficultyInstance;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.entity.SpawnGroupData;
import net.minecraft.world.entity.SpawnPlacements;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LevelAccessor;
import net.minecraft.world.level.LevelReader;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.ServerLevelAccessor;
import net.minecraft.world.level.StructureManager;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeGenerationSettings;
import net.minecraft.world.level.biome.BiomeSpecialEffects;
import net.minecraft.world.level.biome.MobSpawnSettings;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.levelgen.FlatLevelSource;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.storage.LevelData;
import net.minecraft.world.phys.AABB;

/** Drives the real NaturalSpawner through controlled successful and rejected attempts. */
public final class NaturalSpawnAttemptOracle {
    static sun.misc.Unsafe unsafe;

    static String point(double x, double y, double z) {
        return (int) Math.floor(x) + "," + (int) Math.floor(y) + "," + (int) Math.floor(z);
    }

    static class ProbeLevel extends ServerLevel {
        JsonObject config;
        List<String> events;
        ProbeCache cache;
        ProbePlayer player;
        Holder<Biome> biome;
        ProbeLevel() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        void drawRandom() { random.nextInt(); }
        @Override public StructureManager structureManager() { return null; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
        @Override public Player getNearestPlayer(double x, double y, double z, double radius, boolean affectsSpawning) {
            events.add("P:" + point(x, y, z));
            return config.get("player").getAsBoolean() ? player : null;
        }
        @Override public LevelData.RespawnData getRespawnData() {
            events.add("S");
            if (config.get("spawn").isJsonNull())
                return LevelData.RespawnData.of(Level.NETHER, BlockPos.ZERO, 0, 0);
            var pos = config.getAsJsonArray("spawn");
            return LevelData.RespawnData.of(Level.OVERWORLD,
                new BlockPos(pos.get(0).getAsInt(), pos.get(1).getAsInt(), pos.get(2).getAsInt()), 0, 0);
        }
        @Override public ResourceKey<Level> dimension() { return Level.OVERWORLD; }
        @Override public boolean canSpawnEntitiesInChunk(ChunkPos pos) {
            events.add("C:" + pos.x() + "," + pos.z());
            return config.get("neighbor").getAsBoolean();
        }
        @Override public Holder<Biome> getBiome(BlockPos pos) { events.add("B"); return biome; }
        @Override public boolean noCollision(AABB bounds) { events.add("N"); return config.get("type_ok").getAsBoolean(); }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public DifficultyInstance getCurrentDifficultyAt(BlockPos pos) { events.add("U"); return null; }
        @Override public void addFreshEntityWithPassengers(Entity entity) { events.add("A"); }
    }

    static class ProbeCache extends ServerChunkCache {
        ProbeGenerator generator;
        ProbeCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ProbeGenerator getGenerator() { return generator; }
    }

    static class ProbeGenerator extends FlatLevelSource {
        ProbeLevel level;
        WeightedList<MobSpawnSettings.SpawnerData> spawns;
        ProbeGenerator() { super(null); }
        @Override public WeightedList<MobSpawnSettings.SpawnerData> getMobsAt(
            Level world, StructureManager structures, MobCategory category, BlockPos pos) {
            level.events.add("M");
            if (level.config.get("draw_list").getAsBoolean()) level.drawRandom();
            return spawns;
        }
    }

    static class ProbeChunk extends LevelChunk {
        ProbeLevel level;
        ChunkPos source;
        ProbeChunk() { super((Level) null, (ChunkPos) null); }
        @Override public ChunkPos getPos() { return source; }
        @Override public BlockState getBlockState(BlockPos pos) {
            level.events.add("I");
            return level.config.get("conductor").getAsBoolean()
                ? Blocks.STONE.defaultBlockState() : Blocks.AIR.defaultBlockState();
        }
    }

    static class ProbePlayer extends ServerPlayer {
        ProbeLevel level;
        ProbePlayer() { super(null, null, null, null); }
        @Override public double distanceToSqr(double x, double y, double z) {
            return level.config.get("distance").getAsDouble();
        }
    }

    static class ProbeGroup implements SpawnGroupData {
        final int count;
        ProbeGroup(int count) { this.count = count; }
    }

    static class ProbeMob extends Pig {
        ProbeLevel probeLevel;
        EntityType<?> probeType;
        BlockPos probePos;
        ProbeMob() { super(null, null); }
        @Override public EntityType<?> getType() { return probeType; }
        @Override public BlockPos blockPosition() { return probePos; }
        @Override public void snapTo(double x, double y, double z, float yaw, float pitch) {
            probePos = new BlockPos((int) Math.floor(x), (int) Math.floor(y), (int) Math.floor(z));
            probeLevel.events.add("T:" + point(x, y, z) + ":" + Float.floatToRawIntBits(yaw));
        }
        @Override public boolean checkSpawnRules(LevelAccessor level, EntitySpawnReason reason) {
            probeLevel.events.add("R");
            if (probeLevel.config.get("draw_rules").getAsBoolean()) probeLevel.drawRandom();
            return probeLevel.config.get("rules").getAsBoolean();
        }
        @Override public boolean checkSpawnObstruction(LevelReader level) {
            probeLevel.events.add("O"); return probeLevel.config.get("obstruction").getAsBoolean();
        }
        @Override public SpawnGroupData finalizeSpawn(ServerLevelAccessor level, DifficultyInstance difficulty,
            EntitySpawnReason reason, SpawnGroupData previous) {
            int count = previous == null ? 0 : ((ProbeGroup) previous).count;
            probeLevel.events.add("F:" + count);
            if (probeLevel.config.get("draw_finalize").getAsBoolean()) probeLevel.drawRandom();
            return new ProbeGroup(count + 1);
        }
        @Override public int getMaxSpawnClusterSize() {
            probeLevel.events.add("L"); return probeLevel.config.get("cluster").getAsInt();
        }
        @Override public boolean isMaxGroupSizeReached(int count) {
            probeLevel.events.add("G:" + count); return count >= probeLevel.config.get("group_max").getAsInt();
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (sun.misc.Unsafe) field.get(null);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var factoryField = EntityType.class.getDeclaredField("factory");
        var placementField = SpawnPlacements.class.getDeclaredField("DATA_BY_TYPE");
        placementField.setAccessible(true);
        ((Map<?, ?>) placementField.get(null)).remove(EntityTypes.PIG);
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var item : cases) {
            var config = item.getAsJsonObject();
            var world = (ProbeLevel) unsafe.allocateInstance(ProbeLevel.class);
            world.config = config;
            world.events = new ArrayList<>();
            world.biome = Holder.direct(new Biome.BiomeBuilder()
                .temperature(0.8f).downfall(0.4f).hasPrecipitation(true)
                .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
                .generationSettings(BiomeGenerationSettings.EMPTY).build());
            world.player = (ProbePlayer) unsafe.allocateInstance(ProbePlayer.class);
            world.player.level = world;
            world.cache = (ProbeCache) unsafe.allocateInstance(ProbeCache.class);
            world.cache.generator = (ProbeGenerator) unsafe.allocateInstance(ProbeGenerator.class);
            world.cache.generator.level = world;
            var type = EntityTypes.PIG;
            EntityType.EntityFactory<Pig> factory = (entityType, level) -> {
                world.events.add("E");
                if (world.config.get("draw_create").getAsBoolean()) world.drawRandom();
                if (!world.config.get("create").getAsBoolean()) return null;
                try {
                    var mob = (ProbeMob) unsafe.allocateInstance(ProbeMob.class);
                    mob.probeLevel = world;
                    mob.probeType = entityType;
                    return mob;
                } catch (InstantiationException error) { throw new RuntimeException(error); }
            };
            unsafe.putObject(type, unsafe.objectFieldOffset(factoryField), factory);
            var count = config.getAsJsonObject("count");
            IntProvider provider = count.has("constant") ? ConstantInt.of(count.get("constant").getAsInt())
                : UniformInt.of(count.get("min").getAsInt(), count.get("max").getAsInt());
            var entry = new MobSpawnSettings.SpawnerData(type, provider);
            world.cache.generator.spawns = config.get("empty").getAsBoolean()
                ? WeightedList.of() : WeightedList.<MobSpawnSettings.SpawnerData>builder().add(entry, 1).build();
            var chunk = (ProbeChunk) unsafe.allocateInstance(ProbeChunk.class);
            chunk.level = world;
            var source = config.getAsJsonArray("source");
            chunk.source = new ChunkPos(source.get(0).getAsInt(), source.get(1).getAsInt());
            var start = config.getAsJsonArray("initial");
            var initial = new BlockPos(start.get(0).getAsInt(), start.get(1).getAsInt(), start.get(2).getAsInt());
            var random = new LegacyRandomSource(config.get("seed").getAsLong());
            randomField.set(world, random);
            NaturalSpawner.spawnCategoryForPosition(MobCategory.CREATURE, world, chunk, initial,
                (entityType, level, pos, sourceChunk) -> {
                    world.events.add("K"); return config.get("cost_ok").getAsBoolean();
                },
                (mob, sourceChunk) -> {
                    world.events.add("D");
                    if (config.get("draw_after").getAsBoolean()) world.drawRandom();
                });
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
