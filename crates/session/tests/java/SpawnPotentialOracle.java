import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap;
import java.nio.file.*;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LocalMobCapCalculator;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.PotentialCalculator;
import net.minecraft.world.level.chunk.ChunkAccess;

/** Calls the real SpawnState and PotentialCalculator with controlled inputs. */
public final class SpawnPotentialOracle {
    static class ProbeLevel extends ServerLevel {
        EnvironmentAttributeSystem attributes;
        ProbeLevel() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
    }

    static class ProbeMob extends Pig {
        EntityType<?> probeType;
        BlockPos probePos;
        Level probeLevel;
        ProbeMob() { super(null, null); }
        @Override public EntityType<?> getType() { return probeType; }
        @Override public BlockPos blockPosition() { return probePos; }
        @Override public Level level() { return probeLevel; }
    }

    static class ProbeCaps extends LocalMobCapCalculator {
        ProbeCaps() { super(null); }
        @Override public void addMob(ChunkPos chunk, MobCategory category) {}
    }

    static BlockPos position(JsonObject op) {
        var value = op.getAsJsonArray("position");
        return new BlockPos(value.get(0).getAsInt(), value.get(1).getAsInt(), value.get(2).getAsInt());
    }

    static double number(JsonElement value) {
        if (!value.isJsonPrimitive() || !value.getAsJsonPrimitive().isString()) return value.getAsDouble();
        return switch (value.getAsString()) {
            case "NaN" -> Double.NaN;
            case "Infinity" -> Double.POSITIVE_INFINITY;
            case "-Infinity" -> Double.NEGATIVE_INFINITY;
            case "-0.0" -> -0.0;
            default -> throw new IllegalArgumentException("unknown number " + value);
        };
    }

    static String bits(double value) {
        return Double.isNaN(value) ? "nan" : String.format("%016x", Double.doubleToRawLongBits(value));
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

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (ProbeLevel) unsafe.allocateInstance(ProbeLevel.class);
        var mob = (ProbeMob) unsafe.allocateInstance(ProbeMob.class);
        mob.probeLevel = level;
        var stateType = NaturalSpawner.SpawnState.class;
        var constructor = stateType.getDeclaredConstructor(int.class, Object2IntOpenHashMap.class,
            PotentialCalculator.class, LocalMobCapCalculator.class);
        constructor.setAccessible(true);
        var canSpawn = stateType.getDeclaredMethod("canSpawn", EntityType.class, Level.class,
            BlockPos.class, ChunkAccess.class);
        canSpawn.setAccessible(true);
        var afterSpawn = stateType.getDeclaredMethod("afterSpawn", Mob.class, ChunkAccess.class);
        afterSpawn.setAccessible(true);
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var output = new JsonArray();
        for (var item : cases) {
            var potential = new PotentialCalculator();
            var state = constructor.newInstance(289, new Object2IntOpenHashMap<MobCategory>(),
                potential, new ProbeCaps());
            var results = new JsonArray();
            for (var raw : item.getAsJsonArray()) {
                var op = raw.getAsJsonObject();
                var pos = position(op);
                switch (op.get("op").getAsString()) {
                    case "add" -> potential.addCharge(pos, number(op.get("charge")));
                    case "energy" -> results.add(bits(potential.getPotentialEnergyChange(pos, number(op.get("charge")))));
                    case "check", "spawn", "existing" -> {
                        var type = BuiltInRegistries.ENTITY_TYPE.getValue(Identifier.parse(op.get("type").getAsString()));
                        level.attributes = attributes(op.getAsJsonObject("costs"));
                        switch (op.get("op").getAsString()) {
                            case "check" -> results.add((boolean) canSpawn.invoke(state, type, level, pos, null));
                            case "spawn" -> {
                                mob.probeType = type;
                                mob.probePos = pos;
                                afterSpawn.invoke(state, mob, null);
                            }
                            case "existing" -> {
                                var settings = level.attributes.getValue(
                                    net.minecraft.world.attribute.EnvironmentAttributes.NATURAL_MOB_SPAWNS, pos);
                                var cost = settings.getMobSpawnCost(type);
                                if (cost != null) potential.addCharge(pos, cost.charge());
                            }
                        }
                    }
                    default -> throw new IllegalArgumentException("unknown operation " + op);
                }
            }
            output.add(results);
        }
        Files.writeString(Path.of(args[1]), output.toString());
    }
}
