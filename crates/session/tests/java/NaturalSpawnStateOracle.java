import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import it.unimi.dsi.fastutil.longs.Long2ObjectMap;
import java.nio.file.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LocalMobCapCalculator;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;

/** Exercise actual createState, category caps, and the after-spawn callback. */
public final class NaturalSpawnStateOracle {
    static class ProbeLevel extends ServerLevel {
        EnvironmentAttributeSystem attributes;
        List<Entity> entities;
        ProbeLevel() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
        @Override public Iterable<Entity> getAllEntities() { return entities; }
    }

    static class ProbeMob extends Pig {
        EntityType<?> probeType;
        BlockPos probePos;
        Level probeLevel;
        boolean persistent;
        boolean customPersistent;
        ProbeMob() { super(null, null); }
        @Override public EntityType<?> getType() { return probeType; }
        @Override public BlockPos blockPosition() { return probePos; }
        @Override public Level level() { return probeLevel; }
        @Override public boolean isPersistenceRequired() { return persistent; }
        @Override public boolean requiresCustomPersistence() { return customPersistent; }
    }

    static class ProbeEntity extends ItemEntity {
        EntityType<?> probeType;
        BlockPos probePos;
        ProbeEntity() { super(null, (Level) null); }
        @Override public EntityType<?> getType() { return probeType; }
        @Override public BlockPos blockPosition() { return probePos; }
    }

    static class ProbeChunk extends LevelChunk {
        ChunkPos probePos;
        ProbeChunk() { super((Level) null, (ChunkPos) null); }
        @Override public ChunkPos getPos() { return probePos; }
    }

    static BlockPos position(JsonObject value) {
        var pos = value.getAsJsonArray("position");
        return new BlockPos(pos.get(0).getAsInt(), pos.get(1).getAsInt(), pos.get(2).getAsInt());
    }

    static EntityType<?> type(JsonObject value) {
        return BuiltInRegistries.ENTITY_TYPE.getValue(Identifier.parse(value.get("type").getAsString()));
    }

    static MobCategory category(JsonObject value) {
        return MobCategory.valueOf(value.get("category").getAsString().toUpperCase(Locale.ROOT));
    }

    static EnvironmentAttributeSystem attributes(JsonObject costs) {
        var settings = new JsonObject();
        settings.add("spawns_by_category", new JsonObject());
        settings.add("spawn_costs", costs);
        var value = new JsonObject();
        value.add("minecraft:gameplay/natural_mob_spawns", settings);
        var map = EnvironmentAttributeMap.CODEC.parse(JsonOps.INSTANCE, value).getOrThrow();
        return EnvironmentAttributeSystem.builder().addConstantLayer(map).build();
    }

    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var player = (ServerPlayer) unsafe.allocateInstance(ServerPlayer.class);
        player.setId(1);
        var playersField = LocalMobCapCalculator.class.getDeclaredField("playersNearChunk");
        playersField.setAccessible(true);
        var canSpawn = NaturalSpawner.SpawnState.class.getDeclaredMethod("canSpawn",
            EntityType.class, Level.class, BlockPos.class, ChunkAccess.class);
        canSpawn.setAccessible(true);
        var afterSpawn = NaturalSpawner.SpawnState.class.getDeclaredMethod("afterSpawn",
            Mob.class, ChunkAccess.class);
        afterSpawn.setAccessible(true);
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var item : cases) {
            var test = item.getAsJsonObject();
            var level = (ProbeLevel) unsafe.allocateInstance(ProbeLevel.class);
            level.attributes = attributes(test.getAsJsonObject("costs"));
            level.entities = new ArrayList<>();
            var chunk = (ProbeChunk) unsafe.allocateInstance(ProbeChunk.class);
            var caps = new LocalMobCapCalculator(null);
            var players = (Long2ObjectMap<List<ServerPlayer>>) playersField.get(caps);
            var fullChunks = new HashSet<Long>();
            var fullFacts = new HashMap<Long, Boolean>();
            var nearFacts = new HashMap<Long, Boolean>();
            for (var raw : test.getAsJsonArray("entities")) {
                var entry = raw.getAsJsonObject();
                var pos = position(entry);
                var chunkPos = ChunkPos.containing(pos).pack();
                var full = entry.get("full").getAsBoolean();
                var near = entry.get("near").getAsBoolean();
                if (fullFacts.putIfAbsent(chunkPos, full) != null && fullFacts.get(chunkPos) != full)
                    throw new AssertionError("conflicting FULL state");
                if (nearFacts.putIfAbsent(chunkPos, near) != null && nearFacts.get(chunkPos) != near)
                    throw new AssertionError("conflicting player range");
                if (full) fullChunks.add(chunkPos);
                if (entry.get("mob").getAsBoolean()) {
                    var mob = (ProbeMob) unsafe.allocateInstance(ProbeMob.class);
                    mob.probeType = type(entry);
                    mob.probePos = pos;
                    mob.probeLevel = level;
                    mob.persistent = entry.get("persistent").getAsBoolean();
                    mob.customPersistent = entry.get("custom").getAsBoolean();
                    level.entities.add(mob);
                } else {
                    var entity = (ProbeEntity) unsafe.allocateInstance(ProbeEntity.class);
                    entity.probeType = type(entry);
                    entity.probePos = pos;
                    level.entities.add(entity);
                }
            }
            for (var raw : test.getAsJsonArray("operations")) {
                var op = raw.getAsJsonObject();
                if (!op.has("near")) continue;
                var chunkPos = ChunkPos.containing(position(op)).pack();
                var near = op.get("near").getAsBoolean();
                if (nearFacts.putIfAbsent(chunkPos, near) != null && nearFacts.get(chunkPos) != near)
                    throw new AssertionError("conflicting player range");
            }
            for (var entry : nearFacts.entrySet())
                players.put(entry.getKey().longValue(), entry.getValue() ? List.of(player) : List.of());
            NaturalSpawner.ChunkGetter getter = (packed, consumer) -> {
                if (fullChunks.contains(packed)) {
                    chunk.probePos = ChunkPos.unpack(packed);
                    consumer.accept(chunk);
                }
            };
            var state = NaturalSpawner.createState(test.get("spawnable_chunks").getAsInt(), level, getter, caps);
            var results = new JsonArray();
            for (var raw : test.getAsJsonArray("operations")) {
                var op = raw.getAsJsonObject();
                if (op.has("costs")) level.attributes = attributes(op.getAsJsonObject("costs"));
                switch (op.get("op").getAsString()) {
                    case "counts" -> {
                        var counts = new JsonObject();
                        for (var category : MobCategory.values())
                            counts.addProperty(category.getSerializedName(), state.getMobCategoryCounts().getInt(category));
                        results.add(counts);
                    }
                    case "select" -> {
                        var selected = new JsonArray();
                        for (var category : NaturalSpawner.getFilteredSpawningCategories(state,
                            op.get("enemies").getAsBoolean(), op.get("persistent").getAsBoolean()))
                            selected.add(category.getSerializedName());
                        results.add(selected);
                    }
                    case "local" -> results.add(caps.canSpawn(category(op), ChunkPos.containing(position(op))));
                    case "check" -> results.add((boolean) canSpawn.invoke(state, type(op), level, position(op), null));
                    case "spawn" -> {
                        var mob = (ProbeMob) unsafe.allocateInstance(ProbeMob.class);
                        mob.probeType = type(op);
                        mob.probePos = position(op);
                        mob.probeLevel = level;
                        afterSpawn.invoke(state, mob, null);
                    }
                    default -> throw new IllegalArgumentException("unknown operation " + op);
                }
            }
            output.add(results);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
