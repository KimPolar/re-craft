import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import it.unimi.dsi.fastutil.longs.LongSet;
import it.unimi.dsi.fastutil.longs.LongSets;
import java.nio.file.*;
import java.util.*;
import java.util.function.Consumer;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.*;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biomes;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.GenerationStep;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.levelgen.structure.*;
import net.minecraft.world.level.levelgen.structure.pieces.*;
import net.minecraft.world.level.levelgen.structure.structures.BuriedTreasureStructure;

public final class StructureSpawnSelectionOracle {
    static final class Piece extends StructurePiece {
        Piece(BoundingBox bounds) { super(null, 0, bounds); }
        protected void addAdditionalSaveData(StructurePieceSerializationContext context, CompoundTag tag) {}
        public void postProcess(WorldGenLevel level, StructureManager manager, ChunkGenerator generator,
                RandomSource random, BoundingBox bounds, ChunkPos chunk, BlockPos position) {}
    }

    static final class World extends ServerLevel {
        EnvironmentAttributeSystem attributes;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
    }

    static final class Manager extends StructureManager {
        final Structure structure;
        final StructureStart start;
        Manager(Structure structure, StructureStart start) {
            super(null, null, null);
            this.structure = structure;
            this.start = start;
        }
        @Override public Map<Structure, LongSet> getAllStructuresAt(BlockPos position) {
            return Map.of(structure, LongSets.singleton(0));
        }
        @Override public void fillStartsForStructure(Structure structure, LongSet refs, Consumer<StructureStart> consumer) {
            if (this.structure == structure && start.isValid()) consumer.accept(start);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var registries = VanillaRegistries.createWorldLookup();
        var biome = registries.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var generator = WorldPresets.getNormalOverworld(registries).generator();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var defaultSettings = JsonParser.parseString("""
            {"gameplay/natural_mob_spawns":{"spawns_by_category":{"monster":[
              {"type":"minecraft:zombie","weight":1,"count":1}]},"spawn_costs":{}}}
            """);
        var attributes = EnvironmentAttributeMap.CODEC.parse(JsonOps.INSTANCE, defaultSettings).getOrThrow();
        world.attributes = EnvironmentAttributeSystem.builder().addConstantLayer(attributes).build();
        var cases = JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonArray();
        var results = new JsonArray();
        for (var item : cases) {
            var test = item.getAsJsonObject();
            var override = StructureSpawnOverride.CODEC.parse(JsonOps.INSTANCE, test.get("override")).getOrThrow();
            var adjustment = TerrainAdjustment.valueOf(test.get("adjustment").getAsString().toUpperCase(Locale.ROOT));
            var settings = new Structure.StructureSettings(HolderSet.direct(biome), Map.of(MobCategory.MONSTER, override),
                GenerationStep.Decoration.SURFACE_STRUCTURES, adjustment);
            var structure = new BuriedTreasureStructure(settings);
            List<StructurePiece> pieces = new ArrayList<>();
            for (var box : test.getAsJsonArray("pieces")) {
                var b = box.getAsJsonArray();
                pieces.add(new Piece(new BoundingBox(b.get(0).getAsInt(), b.get(1).getAsInt(), b.get(2).getAsInt(),
                    b.get(3).getAsInt(), b.get(4).getAsInt(), b.get(5).getAsInt())));
            }
            var start = new StructureStart(structure, new ChunkPos(0, 0), 0, new PiecesContainer(pieces));
            var manager = new Manager(structure, start);
            var points = new JsonArray();
            for (var point : test.getAsJsonArray("points")) {
                var p = point.getAsJsonArray();
                var position = new BlockPos(p.get(0).getAsInt(), p.get(1).getAsInt(), p.get(2).getAsInt());
                var list = generator.getMobsAt(world, manager, MobCategory.MONSTER, position);
                var random = new LegacyRandomSource(42);
                var selected = list.getRandom(random);
                if (selected.isEmpty()) points.add(JsonNull.INSTANCE);
                else points.add(BuiltInRegistries.ENTITY_TYPE.getKey(selected.orElseThrow().type()).toString());
            }
            results.add(points);
        }
        Files.writeString(Path.of(args[1]), results.toString());
    }
}
