import com.mojang.authlib.GameProfile;
import com.mojang.serialization.Codec;
import com.mojang.serialization.Dynamic;
import com.mojang.serialization.Lifecycle;
import java.io.DataInput;
import java.io.DataOutput;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.Set;
import java.util.TreeSet;
import java.util.UUID;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.Registries;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.*;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.storage.*;
import net.minecraft.world.level.levelgen.WorldGenSettings;
import net.minecraft.world.level.levelgen.structure.*;
import net.minecraft.world.level.levelgen.structure.pieces.*;
import net.minecraft.world.level.levelgen.structure.structures.RuinedPortalPiece;
import net.minecraft.world.level.levelgen.structure.templatesystem.*;
import net.minecraft.world.level.gamerules.GameRuleMap;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.storage.PrimaryLevelData;
import net.minecraft.world.entity.ai.village.poi.PoiSection;
import net.minecraft.world.phys.Vec3;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityProcessor;
import net.minecraft.world.Difficulty;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.level.storage.TagValueOutput;

/** Validate a disposable generated world and rewrite all listed chunks with Java. */
public class GeneratedWorldJavaOracle {
    private static RegistryAccess entityAccess;
    private static CompoundTag drownedReloadMovement;
    private static final class TestLevel extends ClientLevel {
        TestLevel() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public int getNextEntityId() { return 1; }
    }
    private static final class TestPlayer extends Player {
        TestPlayer(Level level, UUID uuid) { super(level, new GameProfile(uuid, "Oracle")); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
    }
    private static final class TestEntityLevel extends ClientLevel {
        ClientLevel.ClientLevelData data;
        TestEntityLevel() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public int getNextEntityId() { return 1; }
        @Override public ClientLevel.ClientLevelData getLevelData() { return data; }
        @Override public RegistryAccess registryAccess() { return entityAccess; }
        @Override public net.minecraft.world.flag.FeatureFlagSet enabledFeatures() {
            return net.minecraft.world.flag.FeatureFlags.VANILLA_SET;
        }
    }

    private static TestEntityLevel entityLevel(Difficulty difficulty) throws Exception {
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var level = (TestEntityLevel) ((sun.misc.Unsafe) field.get(null)).allocateInstance(TestEntityLevel.class);
        level.data = new ClientLevel.ClientLevelData(difficulty, false, false);
        return level;
    }

    private static <T> Registry<T> copyRegistry(HolderLookup.Provider lookup, ResourceKey<? extends Registry<T>> key) {
        var registry = new MappedRegistry<T>(key, Lifecycle.stable());
        lookup.lookupOrThrow(key).listElements().forEach(holder ->
                registry.register(holder.key(), holder.value(), RegistrationInfo.BUILT_IN));
        return registry.freeze();
    }

    /** Exercise Java's structure objects, not only the opaque chunk NBT. */
    private static final class StructureVerifier {
        private final StructurePieceSerializationContext context;
        private final RegistryAccess access;
        private final StructureTemplateManager manager;
        private final java.lang.reflect.Method unpackStarts, unpackReferences, pack;
        private final Set<String> starts = new HashSet<>();
        private final Set<String> references = new HashSet<>();
        private int portalStarts, portalReferences, mineshaftStarts, mineshaftReferences;

        StructureVerifier(HolderLookup.Provider lookup) throws Exception {
            var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
            field.setAccessible(true);
            manager = (StructureTemplateManager) ((sun.misc.Unsafe) field.get(null))
                    .allocateInstance(StructureTemplateManager.class);
            var templates = new HashMap<Identifier, Optional<StructureTemplate>>();
            for (int i = 1; i <= 13; i++) {
                var name = i <= 10 ? "portal_" + i : "giant_portal_" + (i - 10);
                var id = Identifier.withDefaultNamespace("ruined_portal/" + name);
                var template = new StructureTemplate();
                try (var stream = GeneratedWorldJavaOracle.class.getClassLoader().getResourceAsStream(
                        "data/minecraft/structure/ruined_portal/" + name + ".nbt")) {
                    if (stream == null) throw new AssertionError("portal template missing: " + id);
                    template.load(BuiltInRegistries.BLOCK, NbtIo.readCompressed(stream, NbtAccounter.unlimitedHeap()));
                }
                templates.put(id, Optional.of(template));
            }
            var repository = StructureTemplateManager.class.getDeclaredField("structureRepository");
            repository.setAccessible(true);
            repository.set(manager, templates);
            var blocks = new MappedRegistry<Block>(Registries.BLOCK, Lifecycle.stable());
            blocks.bindTags(Map.of(BlockTags.FEATURES_CANNOT_REPLACE, List.of()));
            blocks.freeze();
            access = new RegistryAccess.ImmutableRegistryAccess(List.of(blocks, copyRegistry(lookup, Registries.STRUCTURE)));
            context = new StructurePieceSerializationContext(null, access, manager);
            unpackStarts = SerializableChunkData.class.getDeclaredMethod("unpackStructureStart",
                    StructurePieceSerializationContext.class, CompoundTag.class, long.class);
            unpackReferences = SerializableChunkData.class.getDeclaredMethod("unpackStructureReferences",
                    RegistryAccess.class, ChunkPos.class, CompoundTag.class);
            pack = SerializableChunkData.class.getDeclaredMethod("packStructureData",
                    StructurePieceSerializationContext.class, ChunkPos.class, Map.class, Map.class);
            unpackStarts.setAccessible(true);
            unpackReferences.setAccessible(true);
            pack.setAccessible(true);
        }

        private static boolean isPortal(String key) {
            return key.equals("minecraft:ruined_portal") || key.startsWith("minecraft:ruined_portal_");
        }

        private static boolean isMineshaft(String key) {
            return key.equals("minecraft:mineshaft") || key.equals("minecraft:mineshaft_mesa");
        }

        private static boolean isSupported(String key) {
            return isPortal(key) || isMineshaft(key);
        }

        CompoundTag verify(CompoundTag structures, ChunkPos pos, long seed, boolean collect) throws Exception {
            var originalStarts = structures.getCompoundOrEmpty("starts");
            var originalRefs = structures.getCompoundOrEmpty("References");
            var checkedStarts = new CompoundTag();
            var checkedRefs = new CompoundTag();
            for (var key : originalStarts.keySet()) if (isSupported(key)) checkedStarts.put(key, originalStarts.get(key));
            for (var key : originalRefs.keySet()) if (isSupported(key)) checkedRefs.put(key, originalRefs.get(key));
            var checked = new CompoundTag();
            checked.put("starts", checkedStarts);
            checked.put("References", checkedRefs);
            var decodedStarts = (Map<?, ?>) unpackStarts.invoke(null, context, checked, seed);
            var decodedRefs = (Map<?, ?>) unpackReferences.invoke(null, access, pos, checked);
            if (decodedStarts.size() != checkedStarts.size() || decodedRefs.size() != checkedRefs.size())
                throw new AssertionError("structure start or reference was dropped in chunk " + pos);
            for (var value : decodedStarts.values()) {
                var start = (StructureStart) value;
                if (start.isValid() && (!start.getChunkPos().equals(pos) || start.getPieces().isEmpty()))
                    throw new AssertionError("invalid structure start or pieces in chunk " + pos);
            }
            var repacked = (CompoundTag) pack.invoke(null, context, pos, decodedStarts, decodedRefs);
            var repackedStarts = repacked.getCompoundOrEmpty("starts");
            var repackedRefs = repacked.getCompoundOrEmpty("References");
            if (!checkedStarts.equals(repackedStarts) || !checkedRefs.keySet().equals(repackedRefs.keySet()))
                throw new AssertionError("structure start or reference key changed in chunk " + pos);
            for (var key : checkedRefs.keySet()) {
                var before = checkedRefs.getLongArray(key).orElseThrow();
                var after = repackedRefs.getLongArray(key).orElseThrow();
                var first = new HashSet<Long>();
                var second = new HashSet<Long>();
                for (var value : before) first.add(value);
                for (var value : after) second.add(value);
                if (first.size() != before.length || second.size() != after.length || !first.equals(second))
                    throw new AssertionError("structure reference membership changed in chunk " + pos);
            }
            var normalized = structures.copy();
            var starts = normalized.getCompoundOrEmpty("starts");
            var refs = normalized.getCompoundOrEmpty("References");
            for (var key : checkedStarts.keySet()) starts.put(key, repackedStarts.get(key));
            for (var key : checkedRefs.keySet()) refs.put(key, repackedRefs.get(key));
            if (!collect) return normalized;
            for (var key : checkedStarts.keySet()) {
                var start = checkedStarts.getCompoundOrEmpty(key);
                if (!start.getStringOr("id", "").equals("INVALID")) {
                    this.starts.add(key + " " + pos.pack());
                    if (isPortal(key)) portalStarts++;
                    else mineshaftStarts++;
                }
            }
            for (var key : checkedRefs.keySet()) {
                for (var source : checkedRefs.getLongArray(key).orElseThrow()) {
                    references.add(key + " " + source);
                    if (isPortal(key)) portalReferences++;
                    else mineshaftReferences++;
                }
            }
            return normalized;
        }

        void finish() {
            for (var reference : references) if (!starts.contains(reference))
                throw new AssertionError("structure reference has no saved valid start: " + reference);
        }
    }

    private static void verifyPortalOracle() throws Exception {
        var lookup = VanillaRegistries.createWorldLookup();
        var verifier = new StructureVerifier(lookup);
        var id = Identifier.withDefaultNamespace("ruined_portal/portal_1");
        var structure = lookup.lookupOrThrow(Registries.STRUCTURE)
                .getOrThrow(ResourceKey.create(Registries.STRUCTURE,
                        Identifier.withDefaultNamespace("ruined_portal"))).value();
        var pos = new ChunkPos(-3, 3);
        var piece = new RuinedPortalPiece(verifier.access, verifier.manager, new BlockPos(-48, 90, 48),
                RuinedPortalPiece.VerticalPlacement.values()[0],
                new RuinedPortalPiece.Properties(false, 0.2f, false, false, false, false),
                id, verifier.manager.get(id).orElseThrow(), Rotation.NONE, Mirror.NONE, new BlockPos(3, 0, 2));
        var start = new StructureStart(structure, pos, 0, new PiecesContainer(List.of(piece)));
        var starts = new CompoundTag();
        starts.put("minecraft:ruined_portal", start.createTag(verifier.context, pos));
        var references = new CompoundTag();
        references.putLongArray("minecraft:ruined_portal", new long[]{pos.pack()});
        var structures = new CompoundTag();
        structures.put("starts", starts);
        structures.put("References", references);
        verifier.verify(structures, pos, 42L, true);
        verifier.finish();
        if (verifier.portalStarts != 1 || verifier.portalReferences != 1)
            throw new AssertionError("portal oracle did not exercise its fixture");

        var corrupted = structures.copy();
        corrupted.getCompoundOrEmpty("starts").getCompoundOrEmpty("minecraft:ruined_portal")
                .put("Children", new ListTag());
        boolean rejected = false;
        try {
            verifier.verify(corrupted, pos, 42L, false);
        } catch (AssertionError | Exception error) {
            rejected = true;
        }
        if (!rejected) throw new AssertionError("portal oracle accepted an empty start");

        var dangling = new StructureVerifier(lookup);
        var danglingStructures = new CompoundTag();
        danglingStructures.put("starts", new CompoundTag());
        danglingStructures.put("References", references.copy());
        dangling.verify(danglingStructures, new ChunkPos(-2, 3), 42L, true);
        rejected = false;
        try {
            dangling.finish();
        } catch (AssertionError error) {
            rejected = true;
        }
        if (!rejected) throw new AssertionError("portal oracle accepted a reference without its start");

        // Java reconstructs a fastutil set on load, so a saved array can have
        // a different, deterministic iteration order after the next save.
        var collidingRefs = new CompoundTag();
        collidingRefs.putLongArray("minecraft:mineshaft", new long[] { 141733920799L, 107374182425L });
        var collision = new CompoundTag();
        collision.put("starts", new CompoundTag());
        collision.put("References", collidingRefs);
        var normalized = verifier.verify(collision, new ChunkPos(28, 27), 42L, false);
        var actual = normalized.getCompoundOrEmpty("References").getLongArray("minecraft:mineshaft").orElseThrow();
        if (!Arrays.equals(actual, new long[] { 107374182425L, 141733920799L }))
            throw new AssertionError("unexpected Java reference reload order");
        var second = verifier.verify(normalized, new ChunkPos(28, 27), 42L, false)
                .getCompoundOrEmpty("References").getLongArray("minecraft:mineshaft").orElseThrow();
        if (!Arrays.equals(second, new long[] { 141733920799L, 107374182425L }))
            throw new AssertionError("unexpected second Java reference reload order");
    }

    private static void verifyPlayerRoundTrip(CompoundTag saved) throws Exception {
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var level = (TestLevel) ((sun.misc.Unsafe) field.get(null)).allocateInstance(TestLevel.class);
        var registry = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        var player = new TestPlayer(level, UUIDUtil.uuidFromIntArray(saved.getIntArray("UUID").orElseThrow()));
        player.load(TagValueInput.create(ProblemReporter.DISCARDING, registry, saved));
        var output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        player.saveWithoutId(output);
        var restored = output.buildResult();
        for (var key : new String[]{"UUID", "Pos", "Motion", "Rotation", "fall_distance", "OnGround", "Air",
                "Health", "AbsorptionAmount", "foodLevel", "foodTickTimer", "foodSaturationLevel", "foodExhaustionLevel",
                "XpP", "XpLevel", "XpTotal", "Score"}) {
            if (saved.get(key) == null || !Objects.equals(saved.get(key), restored.get(key)))
                throw new AssertionError("generated player field changed on Java load/save: " + key + ": " + saved.get(key) + " != " + restored.get(key));
        }
        if (saved.get("HurtTime") != null && !Objects.equals(saved.get("HurtTime"), restored.get("HurtTime")))
            throw new AssertionError("generated player hurt time changed on Java load/save");
        if (saved.getIntOr("XpSeed", 0) != 0 && !Objects.equals(saved.get("XpSeed"), restored.get("XpSeed")))
            throw new AssertionError("generated player enchantment seed changed");
        if (!saved.getListOrEmpty("Inventory").isEmpty()) {
            for (var key : new String[]{"Inventory", "SelectedItemSlot"}) {
                if (!Objects.equals(saved.get(key), restored.get(key)))
                    throw new AssertionError("generated player inventory field changed on Java load/save: " + key + ": " + saved.get(key) + " != " + restored.get(key));
            }
        }
    }
    private static boolean sameLight(DataLayer a, DataLayer b) {
        return a == null ? b == null : b != null && Arrays.equals(a.getData(), b.getData());
    }

    private static HolderLookup.Provider entityRegistry() {
        var registry = VanillaRegistries.createWorldLookup();
        entityAccess = new RegistryAccess.ImmutableRegistryAccess(java.util.List.of(
                copyRegistry(registry, Registries.PIG_VARIANT),
                copyRegistry(registry, Registries.COW_VARIANT),
                copyRegistry(registry, Registries.CHICKEN_VARIANT),
                copyRegistry(registry, Registries.PIG_SOUND_VARIANT),
                copyRegistry(registry, Registries.COW_SOUND_VARIANT),
                copyRegistry(registry, Registries.CHICKEN_SOUND_VARIANT),
                copyRegistry(registry, Registries.ZOMBIE_NAUTILUS_VARIANT)));
        return registry;
    }

    private static void normalizeEntityAttributes(CompoundTag entity) {
        entity.getList("attributes").ifPresent(attributes -> {
            var ids = new HashSet<String>();
            for (var item : attributes) {
                if (!(item instanceof CompoundTag attribute)) throw new AssertionError("invalid entity attribute");
                var id = attribute.getStringOr("id", "");
                if (id.isEmpty() || !ids.add(id)) throw new AssertionError("missing or duplicate entity attribute " + id);
                attribute.getList("modifiers").ifPresent(modifiers -> {
                    var modifierIds = new HashSet<String>();
                    for (var modifier : modifiers) {
                        if (!(modifier instanceof CompoundTag entry)) throw new AssertionError("invalid attribute modifier");
                        var modifierId = entry.getStringOr("id", "");
                        if (modifierId.isEmpty() || !modifierIds.add(modifierId))
                            throw new AssertionError("missing or duplicate attribute modifier " + modifierId);
                    }
                    modifiers.sort(Comparator.comparing(tag -> ((CompoundTag) tag).getStringOr("id", "")));
                });
            }
            attributes.sort(Comparator.comparing(tag -> ((CompoundTag) tag).getStringOr("id", "")));
        });
        entity.getList("Passengers").ifPresent(passengers -> passengers.forEach(item -> {
            if (!(item instanceof CompoundTag passenger)) throw new AssertionError("invalid entity passenger");
            normalizeEntityAttributes(passenger);
        }));
    }

    /** Observe the Java-only default added when a freshly saved adult drowned is reloaded. */
    private static CompoundTag drownedReloadMovement(HolderLookup.Provider registry, TestEntityLevel level) {
        var fresh = EntityTypes.DROWNED.create(level, EntitySpawnReason.STRUCTURE);
        if (fresh == null) throw new AssertionError("cannot create fresh drowned");
        var first = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        if (!fresh.save(first)) throw new AssertionError("cannot save fresh drowned");
        var original = first.buildResult();
        var initialAttributes = original.getList("attributes").orElseThrow();
        if (!initialAttributes.isEmpty() || original.getByteOr("IsBaby", (byte) -1) != 0)
            throw new AssertionError("fresh drowned is not the expected adult");
        var loaded = EntityType.loadEntityRecursive(TagValueInput.create(ProblemReporter.DISCARDING, registry, original),
                level, EntitySpawnReason.LOAD, EntityProcessor.NOP);
        if (loaded == null) throw new AssertionError("cannot reload fresh drowned");
        var output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        if (!loaded.save(output)) throw new AssertionError("cannot resave fresh drowned");
        var rewritten = output.buildResult();
        var attributes = rewritten.getList("attributes").orElseThrow();
        if (attributes.size() != 1 || !(attributes.get(0) instanceof CompoundTag movement)
                || movement.size() != 2
                || !movement.getStringOr("id", "").equals("minecraft:movement_speed")
                || movement.getDoubleOr("base", Double.NaN) != (double) 0.23f
                || movement.get("modifiers") != null)
            throw new AssertionError("unexpected Java drowned reload attribute: " + attributes);
        var expected = original.copy();
        expected.getList("attributes").orElseThrow().add(movement.copy());
        normalizeEntityAttributes(expected);
        normalizeEntityAttributes(rewritten);
        if (!expected.equals(rewritten)) throw new AssertionError("unexpected Java drowned reload change");
        return movement.copy();
    }

    private static void prepareExpectedEntity(CompoundTag entity, HolderLookup.Provider registry, TestEntityLevel level) {
        if (entity.getStringOr("id", "").equals("minecraft:drowned")
                && entity.getByteOr("IsBaby", (byte) -1) == 0) {
            entity.getList("attributes").ifPresent(attributes -> {
                boolean hasMovement = attributes.stream().anyMatch(item -> item instanceof CompoundTag attribute
                        && attribute.getStringOr("id", "").equals("minecraft:movement_speed"));
                if (!hasMovement) {
                    if (drownedReloadMovement == null) drownedReloadMovement = drownedReloadMovement(registry, level);
                    attributes.add(drownedReloadMovement.copy());
                }
            });
        }
        entity.getList("Passengers").ifPresent(passengers -> passengers.forEach(item -> {
            if (!(item instanceof CompoundTag passenger)) throw new AssertionError("invalid entity passenger");
            prepareExpectedEntity(passenger, registry, level);
        }));
    }

    private static boolean sameEntityAfterReload(CompoundTag original, CompoundTag rewritten,
            HolderLookup.Provider registry, TestEntityLevel level) {
        var expected = original.copy();
        var actual = rewritten.copy();
        prepareExpectedEntity(expected, registry, level);
        normalizeEntityAttributes(expected);
        normalizeEntityAttributes(actual);
        return expected.equals(actual);
    }

    private static CompoundTag verifyEntityRoundTrip(CompoundTag entity, HolderLookup.Provider registry,
            TestEntityLevel level, String location) {
        var id = Identifier.parse(entity.getStringOr("id", ""));
        if (!BuiltInRegistries.ENTITY_TYPE.containsKey(id) || entity.read("Pos", Vec3.CODEC).isEmpty())
            throw new AssertionError("unreadable entity " + id + " in " + location);
        var problems = new ProblemReporter.Collector();
        var loaded = EntityType.loadEntityRecursive(TagValueInput.create(problems, registry, entity),
                level, EntitySpawnReason.LOAD, EntityProcessor.NOP);
        if (loaded == null) throw new AssertionError("cannot load entity " + id + " in " + location);
        var output = TagValueOutput.createWithContext(problems, registry);
        if (!loaded.save(output) || !problems.isEmpty())
            throw new AssertionError("cannot save entity " + id + " in " + location + ": " + problems.getReport());
        var rewritten = output.buildResult();
        if (!sameEntityAfterReload(entity, rewritten, registry, level))
            throw new AssertionError("entity " + id + " changed on Java load/save in " + location + ": " + entity + " != " + rewritten);
        return rewritten;
    }

    private static void verifyDrownedReloadOracle() throws Exception {
        var registry = entityRegistry();
        var level = entityLevel(Difficulty.NORMAL);
        var fresh = EntityTypes.DROWNED.create(level, EntitySpawnReason.STRUCTURE);
        if (fresh == null) throw new AssertionError("cannot create fresh drowned");
        fresh.getAttribute(net.minecraft.world.entity.ai.attributes.Attributes.MAX_HEALTH).setBaseValue(21.0);
        var first = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        if (!fresh.save(first)) throw new AssertionError("cannot save fresh drowned");
        var original = first.buildResult();
        var loaded = EntityType.loadEntityRecursive(TagValueInput.create(ProblemReporter.DISCARDING, registry, original),
                level, EntitySpawnReason.LOAD, EntityProcessor.NOP);
        if (loaded == null) throw new AssertionError("cannot reload fresh drowned");
        var second = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        if (!loaded.save(second)) throw new AssertionError("cannot resave fresh drowned");
        var rewritten = second.buildResult();
        if (!sameEntityAfterReload(original, rewritten, registry, level))
            throw new AssertionError("Java's own fresh drowned did not survive reload");
        var damaged = rewritten.copy();
        damaged.putFloat("Health", 19.0f);
        if (sameEntityAfterReload(original, damaged, registry, level))
            throw new AssertionError("drowned oracle accepted changed health");
        var changedMovement = rewritten.copy();
        var movement = changedMovement.getList("attributes").orElseThrow().stream()
                .map(tag -> (CompoundTag) tag)
                .filter(attribute -> attribute.getStringOr("id", "").equals("minecraft:movement_speed"))
                .findFirst().orElseThrow();
        movement.putDouble("base", 0.5);
        if (sameEntityAfterReload(original, changedMovement, registry, level))
            throw new AssertionError("drowned oracle accepted changed movement speed");
        var missingAttribute = rewritten.copy();
        missingAttribute.getList("attributes").orElseThrow().removeIf(tag ->
                ((CompoundTag) tag).getStringOr("id", "").equals("minecraft:max_health"));
        if (sameEntityAfterReload(original, missingAttribute, registry, level))
            throw new AssertionError("drowned oracle accepted a missing attribute");
    }

    private static int verifyProtoEntities(Path input) throws Exception {
        var registry = entityRegistry();
        var level = entityLevel(Difficulty.NORMAL);
        var document = NbtIo.read(input);
        var entities = document.getListOrEmpty("entities");
        if (entities.isEmpty()) throw new AssertionError("spawned entities missing");
        for (var item : entities) {
            if (!(item instanceof CompoundTag entity)) throw new AssertionError("invalid proto entity");
            verifyEntityRoundTrip(entity, registry, level, input.toString());
        }
        return entities.size();
    }

    private static int verifySidecars(Path world, String kind, Path list, Difficulty difficulty) throws Exception {
        var positions = Files.readAllLines(list);
        var directory = world.resolve("dimensions/minecraft/overworld/" + kind);
        var poiOps = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY)
                .createSerializationContext(NbtOps.INSTANCE);
        int entityCount = 0;
        var entityRegistry = entityRegistry();
        var entityLevel = kind.equals("entities") ? entityLevel(difficulty) : null;
        for (var position : positions) {
            var coordinates = position.split(" ");
            if (coordinates.length != 2) throw new AssertionError("invalid " + kind + " position " + position);
            var pos = new ChunkPos(Integer.parseInt(coordinates[0]), Integer.parseInt(coordinates[1]));
            var file = directory.resolve("r." + Math.floorDiv(pos.x(), 32) + "." + Math.floorDiv(pos.z(), 32) + ".mca");
            try (var region = new RegionFile(new RegionStorageInfo("verification", null, kind), file, directory, RegionFileVersion.VERSION_DEFLATE, false)) {
                CompoundTag original;
                try (var input = region.getChunkDataInputStream(pos)) {
                    if (input == null) throw new AssertionError(kind + " chunk missing: " + pos);
                    original = NbtIo.read((DataInput) input);
                }
                if (original.getIntOr("DataVersion", 0) != 5023) throw new AssertionError(kind + " version: " + pos);
                if (kind.equals("entities")) {
                    if (!original.read("Position", ChunkPos.CODEC).orElseThrow().equals(pos))
                        throw new AssertionError("entity position differs: " + pos);
                    var rewrittenEntities = new ListTag();
                    for (var item : original.getListOrEmpty("Entities")) {
                        if (!(item instanceof CompoundTag entity)) throw new AssertionError("invalid entity: " + pos);
                        rewrittenEntities.add(verifyEntityRoundTrip(entity, entityRegistry, entityLevel, pos.toString()));
                        entityCount++;
                    }
                    original.put("Entities", rewrittenEntities);
                } else {
                    var sections = original.getCompoundOrEmpty("Sections");
                    for (var key : sections.keySet()) {
                        var before = sections.get(key);
                        var packed = PoiSection.Packed.CODEC.parse(poiOps, before).getOrThrow();
                        var encoded = PoiSection.Packed.CODEC.encodeStart(poiOps, packed).getOrThrow();
                        if (!Objects.equals(before, encoded)) throw new AssertionError("POI section changed: "
                                + pos + " " + key + ": " + before + " != " + encoded);
                        sections.put(key, encoded);
                    }
                }
                try (var output = region.getChunkDataOutputStream(pos)) { NbtIo.write(original, (DataOutput) output); }
            }
        }
        return entityCount;
    }

    /** Ensure the region receives the entity returned by Java's save method. */
    private static void verifyEntitySidecarRoundTrip(Path world) throws Exception {
        var registry = entityRegistry();
        var level = entityLevel(Difficulty.NORMAL);
        var drowned = EntityTypes.DROWNED.create(level, EntitySpawnReason.STRUCTURE);
        if (drowned == null) throw new AssertionError("cannot create sidecar test entity");
        var output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        if (!drowned.save(output)) throw new AssertionError("cannot save sidecar test entity");
        var entity = output.buildResult();
        var expected = verifyEntityRoundTrip(entity, registry, level, "sidecar fixture");
        if (entity.equals(expected)) throw new AssertionError("sidecar fixture did not exercise a Java reload change");

        var directory = world.resolve("dimensions/minecraft/overworld/entities");
        Files.createDirectories(directory);
        NbtIo.write(entity, world.resolve("entity-before.nbt"));
        var pos = new ChunkPos(0, 0);
        var file = directory.resolve("r.0.0.mca");
        var chunk = new CompoundTag();
        chunk.putInt("DataVersion", 5023);
        chunk.putIntArray("Position", new int[] { 0, 0 });
        var entities = new ListTag();
        entities.add(entity);
        chunk.put("Entities", entities);
        try (var region = new RegionFile(new RegionStorageInfo("sidecar-fixture", null, "entities"),
                file, directory, RegionFileVersion.VERSION_DEFLATE, false);
             var stream = region.getChunkDataOutputStream(pos)) {
            NbtIo.write(chunk, (DataOutput) stream);
        }
        var positions = world.resolve("entity-positions.txt");
        Files.writeString(positions, "0 0\n");
        if (verifySidecars(world, "entities", positions, Difficulty.NORMAL) != 1)
            throw new AssertionError("sidecar entity count changed");
        try (var region = new RegionFile(new RegionStorageInfo("sidecar-fixture", null, "entities"),
                file, directory, RegionFileVersion.VERSION_DEFLATE, false);
             var stream = region.getChunkDataInputStream(pos)) {
            if (stream == null) throw new AssertionError("rewritten sidecar chunk is missing");
            var rewritten = NbtIo.read((DataInput) stream).getListOrEmpty("Entities");
            if (rewritten.size() != 1 || !expected.equals(rewritten.get(0)))
                throw new AssertionError("region did not receive Java's saved entity");
        }
    }

    private static int verifyRandomSequences(Path world) throws Exception {
        var path = world.resolve("data/minecraft/random_sequences.dat");
        if (!Files.exists(path)) return 0;
        var document = NbtIo.readCompressed(path, NbtAccounter.unlimitedHeap());
        if (document.getIntOr("DataVersion", 0) != 5023 || document.get("data") == null)
            throw new AssertionError("invalid random-sequence saved data");
        var original = document.get("data");
        var sequences = net.minecraft.world.RandomSequences.CODEC.parse(NbtOps.INSTANCE, original).getOrThrow();
        var encoded = net.minecraft.world.RandomSequences.CODEC.encodeStart(NbtOps.INSTANCE, sequences).getOrThrow();
        if (!Objects.equals(original, encoded))
            throw new AssertionError("random-sequence data changed on Java serialization: " + original + " != " + encoded);
        document.put("data", encoded);
        NbtIo.writeCompressed(document, path);
        return 1;
    }

    private static void verifyRandomSequencesSelfTest(Path world) throws Exception {
        var directory = world.resolve("data/minecraft");
        Files.createDirectories(directory);
        var document = new CompoundTag();
        document.putInt("DataVersion", 5023);
        var data = new CompoundTag();
        data.putInt("salt", 0);
        var entries = new CompoundTag();
        var sequence = new CompoundTag();
        sequence.putLongArray("source", new long[] { 42, -91 });
        entries.put("minecraft:blocks/grass", sequence);
        data.put("sequences", entries);
        document.put("data", data);
        var path = directory.resolve("random_sequences.dat");
        NbtIo.writeCompressed(document, path);
        if (verifyRandomSequences(world) != 1)
            throw new AssertionError("random-sequence fixture was not checked");
        if (!document.equals(NbtIo.readCompressed(path, NbtAccounter.unlimitedHeap())))
            throw new AssertionError("random-sequence fixture changed on disk");
    }

    private static void verifyPoiSidecarRoundTrip(Path world) throws Exception {
        var directory = world.resolve("dimensions/minecraft/overworld/poi");
        Files.createDirectories(directory);
        var pos = new ChunkPos(0, 0);
        var file = directory.resolve("r.0.0.mca");
        var chunk = new CompoundTag();
        chunk.putInt("DataVersion", 5023);
        var record = new CompoundTag();
        record.putIntArray("pos", new int[] { 4, 70, 7 });
        record.putString("type", "minecraft:lodestone");
        var records = new ListTag();
        records.add(record);
        var section = new CompoundTag();
        section.putBoolean("Valid", true);
        section.put("Records", records);
        var sections = new CompoundTag();
        sections.put("4", section);
        chunk.put("Sections", sections);
        NbtIo.write(chunk, world.resolve("poi-before.nbt"));
        try (var region = new RegionFile(new RegionStorageInfo("sidecar-fixture", null, "poi"),
                file, directory, RegionFileVersion.VERSION_DEFLATE, false);
             var stream = region.getChunkDataOutputStream(pos)) {
            NbtIo.write(chunk, (DataOutput) stream);
        }
        var positions = world.resolve("poi-positions.txt");
        Files.writeString(positions, "0 0\n");
        verifySidecars(world, "poi", positions, Difficulty.NORMAL);
        try (var region = new RegionFile(new RegionStorageInfo("sidecar-fixture", null, "poi"),
                file, directory, RegionFileVersion.VERSION_DEFLATE, false);
             var stream = region.getChunkDataInputStream(pos)) {
            if (stream == null || !chunk.equals(NbtIo.read((DataInput) stream)))
                throw new AssertionError("POI sidecar changed on Java serialization");
        }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        // The standalone bootstrap does not load item prototypes, which are
        // required when entity or player NBT contains an ItemStack.
        var itemRegistry = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(itemRegistry)) pending.apply();
        if (args[0].equals("--proto-entities")) {
            out.println("PROTO_ENTITIES_OK " + verifyProtoEntities(Path.of(args[1])));
            return;
        }
        if (args[0].equals("--player")) {
            verifyPlayerRoundTrip(NbtIo.read(Path.of(args[1])));
            out.println("PLAYER_OK");
            return;
        }
        if (args[0].equals("--portal-self-test")) {
            verifyPortalOracle();
            out.println("PORTAL_ORACLE_OK");
            return;
        }
        if (args[0].equals("--drowned-self-test")) {
            verifyDrownedReloadOracle();
            out.println("DROWNED_ORACLE_OK");
            return;
        }
        if (args[0].equals("--entity-sidecar-self-test")) {
            verifyDrownedReloadOracle();
            verifyEntitySidecarRoundTrip(Path.of(args[1]));
            verifyPoiSidecarRoundTrip(Path.of(args[1]));
            verifyRandomSequencesSelfTest(Path.of(args[1]));
            out.println("SIDECARS_OK");
            return;
        }
        verifyDrownedReloadOracle();
        var world = Path.of(args[0]);
        long seed = Long.parseLong(args[1]);
        var worldSpawn = new BlockPos(Integer.parseInt(args[2]), Integer.parseInt(args[3]), Integer.parseInt(args[4]));
        var playerSpawn = new BlockPos(Integer.parseInt(args[5]), Integer.parseInt(args[6]), Integer.parseInt(args[7]));
        boolean played = args.length == 17 && args[12].equals("--played");
        if (args.length > 12 && !played) throw new IllegalArgumentException("invalid played-world arguments");
        long expectedGameTime = played ? Long.parseLong(args[13]) : 0L;
        var lookup = VanillaRegistries.createWorldLookup();
        var ops = lookup.createSerializationContext(NbtOps.INSTANCE);

        var level = NbtIo.readCompressed(world.resolve("level.dat"), NbtAccounter.unlimitedHeap()).getCompoundOrEmpty("Data");
        var config = WorldDataConfiguration.CODEC.parse(NbtOps.INSTANCE, level).getOrThrow();
        var settings = LevelSettings.parse(new Dynamic<>(NbtOps.INSTANCE, level), config);
        var loaded = PrimaryLevelData.parse(new Dynamic<>(NbtOps.INSTANCE, level), settings,
            PrimaryLevelData.SpecialWorldProperty.NONE, Lifecycle.stable());
        if (loaded.getGameType() != GameType.SURVIVAL || loaded.getGameTime() != expectedGameTime ||
            !loaded.getRespawnData().dimension().equals(Level.OVERWORLD) || !loaded.getRespawnData().pos().equals(worldSpawn))
            throw new AssertionError("level settings or world spawn differ");
        var generationFile = NbtIo.readCompressed(world.resolve("data/minecraft/world_gen_settings.dat"), NbtAccounter.unlimitedHeap());
        var generation = WorldGenSettings.CODEC.parse(ops, generationFile.get("data")).getOrThrow();
        if (generation.options().seed() != seed || !generation.options().generateStructures())
            throw new AssertionError("world generation settings differ");
        var encoded = WorldGenSettings.CODEC.encodeStart(ops, generation).getOrThrow();
        var decodedAgain = WorldGenSettings.CODEC.parse(ops, encoded).getOrThrow();
        if (!WorldGenSettings.CODEC.encodeStart(ops, decodedAgain).getOrThrow().equals(encoded))
            throw new AssertionError("world generation settings did not survive Java codec");

        var rulesPath = world.resolve("data/minecraft/game_rules.dat");
        var rulesFile = NbtIo.readCompressed(rulesPath, NbtAccounter.unlimitedHeap());
        var originalRules = rulesFile.get("data");
        var rules = GameRuleMap.CODEC.parse(NbtOps.INSTANCE, originalRules).getOrThrow();
        int expectedRandomTickSpeed = args.length > 11 ? Integer.parseInt(args[11]) : 3;
        if (rules.size() != 16 || !rules.get(GameRules.SPAWN_MOBS) ||
            !rules.get(GameRules.SPECTATORS_GENERATE_CHUNKS) ||
            !rules.get(GameRules.ADVANCE_TIME) || !rules.get(GameRules.ADVANCE_WEATHER) ||
            !rules.get(GameRules.WATER_SOURCE_CONVERSION) || rules.get(GameRules.LAVA_SOURCE_CONVERSION) ||
            !rules.get(GameRules.BLOCK_DROPS) || !rules.get(GameRules.ENTITY_DROPS) ||
            !rules.get(GameRules.NATURAL_HEALTH_REGENERATION) || !rules.get(GameRules.FALL_DAMAGE) ||
            rules.get(GameRules.KEEP_INVENTORY) || rules.get(GameRules.IMMEDIATE_RESPAWN) ||
            !rules.get(GameRules.SHOW_DEATH_MESSAGES) || rules.get(GameRules.RANDOM_TICK_SPEED) != expectedRandomTickSpeed ||
            rules.get(GameRules.FIRE_SPREAD_RADIUS_AROUND_PLAYER) != 128 ||
            rules.get(GameRules.RESPAWN_RADIUS) != 10)
            throw new AssertionError("world game rules differ: " + rules);
        var rewrittenRules = GameRuleMap.CODEC.encodeStart(NbtOps.INSTANCE, rules).getOrThrow();
        if (!Objects.equals(originalRules, rewrittenRules)) throw new AssertionError("world game rules changed");
        rulesFile.put("data", rewrittenRules);
        NbtIo.writeCompressed(rulesFile, rulesPath);

        Path playerPath;
        try (var files = Files.list(world.resolve("players/data"))) {
            var players = files.filter(path -> path.getFileName().toString().endsWith(".dat")).toList();
            if (players.size() != 1) throw new AssertionError("expected one player");
            playerPath = players.get(0);
        }
        var player = NbtIo.readCompressed(playerPath, NbtAccounter.unlimitedHeap());
        if (!Arrays.equals(player.getIntArray("UUID").orElseThrow(), level.getIntArray("singleplayer_uuid").orElseThrow()))
            throw new AssertionError("player identity differs");
        var pos = player.getListOrEmpty("Pos");
        double playerX = played ? Double.parseDouble(args[14]) : playerSpawn.getX() + 0.5;
        double playerY = played ? Double.parseDouble(args[15]) : playerSpawn.getY();
        double playerZ = played ? Double.parseDouble(args[16]) : playerSpawn.getZ() + 0.5;
        if (pos.size() != 3 || pos.getDoubleOr(0, Double.NaN) != playerX ||
            pos.getDoubleOr(1, Double.NaN) != playerY || pos.getDoubleOr(2, Double.NaN) != playerZ)
            throw new AssertionError("player spawn differs: " + pos);
        if (!player.getStringOr("Dimension", "").equals("minecraft:overworld")) throw new AssertionError("player dimension differs");
        verifyPlayerRoundTrip(player);

        var biomes = lookup.lookupOrThrow(Registries.BIOME);
        Holder<Biome> defaultBiome = biomes.getOrThrow(ResourceKey.create(Registries.BIOME, Identifier.parse("minecraft:plains")));
        var ids = new IdMapper<Holder<Biome>>();
        biomes.listElements().forEach(ids::add);
        var blockStrategy = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        var biomeStrategy = Strategy.createForBiomes(ids);
        Codec<Holder<Biome>> biomeCodec = Codec.STRING.xmap(
            name -> biomes.getOrThrow(ResourceKey.create(Registries.BIOME, Identifier.parse(name))),
            biome -> biome.unwrapKey().orElseThrow().identifier().toString());
        var factory = new PalettedContainerFactory(blockStrategy, Blocks.AIR.defaultBlockState(),
            PalettedContainer.codecRW(BlockState.CODEC, blockStrategy, Blocks.AIR.defaultBlockState()),
            biomeStrategy, defaultBiome, PalettedContainer.codecRO(biomeCodec, biomeStrategy, defaultBiome));
        var directory = world.resolve("dimensions/minecraft/overworld/region");
        var positions = Files.readAllLines(Path.of(args[8]));
        if (positions.isEmpty()) throw new AssertionError("no saved chunk positions");
        var structures = new StructureVerifier(lookup);
        var structureTypes = new TreeSet<String>();
        for (var position : positions) {
        var coordinates = position.split(" ");
        if (coordinates.length != 2) throw new AssertionError("invalid chunk position " + position);
        var chunkPos = new ChunkPos(Integer.parseInt(coordinates[0]), Integer.parseInt(coordinates[1]));
        var file = directory.resolve("r." + Math.floorDiv(chunkPos.x(), 32) + "." + Math.floorDiv(chunkPos.z(), 32) + ".mca");
        try (var region = new RegionFile(new RegionStorageInfo("verification", null, "region"), file, directory, RegionFileVersion.VERSION_DEFLATE, false)) {
            CompoundTag original;
            try (var input = region.getChunkDataInputStream(chunkPos)) {
                if (input == null) throw new AssertionError("saved chunk missing: " + chunkPos);
                original = NbtIo.read((DataInput) input);
            }
            var first = SerializableChunkData.parse(LevelHeightAccessor.create(-64, 384), factory, original);
            if (first == null) throw new AssertionError("Java could not parse chunk: " + chunkPos);
            structureTypes.addAll(original.getCompoundOrEmpty("structures").getCompoundOrEmpty("starts").keySet());
            var normalizedStructures = structures.verify(original.getCompoundOrEmpty("structures"), chunkPos, seed, true);
            var rewritten = first.write();
            rewritten.put("structures", normalizedStructures);
            var second = SerializableChunkData.parse(LevelHeightAccessor.create(-64, 384), factory, rewritten);
            if (second == null || first.sectionData().size() != second.sectionData().size()) throw new AssertionError("section count differs");
            structures.verify(rewritten.getCompoundOrEmpty("structures"), chunkPos, seed, false);
            for (var before : first.sectionData()) {
                var after = second.sectionData().stream().filter(section -> section.y() == before.y()).findFirst().orElseThrow();
                if ((before.chunkSection() == null) != (after.chunkSection() == null)) throw new AssertionError("section changed");
                if (before.chunkSection() != null) {
                    for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                        if (before.chunkSection().getBlockState(x,y,z) != after.chunkSection().getBlockState(x,y,z)) throw new AssertionError("block changed");
                    for (int y = 0; y < 4; y++) for (int z = 0; z < 4; z++) for (int x = 0; x < 4; x++)
                        if (!before.chunkSection().getNoiseBiome(x,y,z).equals(after.chunkSection().getNoiseBiome(x,y,z))) throw new AssertionError("biome changed");
                }
                if (!sameLight(before.blockLight(), after.blockLight()) || !sameLight(before.skyLight(), after.skyLight())) throw new AssertionError("light changed");
            }
            if (!Objects.equals(first.blockEntities(), second.blockEntities()))
                throw new AssertionError("decoded chunk metadata changed");
            for (var key : new String[]{"block_entities", "block_ticks", "fluid_ticks", "Heightmaps", "PostProcessing"})
                if (!Objects.equals(original.get(key), rewritten.get(key))) throw new AssertionError("chunk " + chunkPos + " field changed: " + key);
            try (var output = region.getChunkDataOutputStream(chunkPos)) { NbtIo.write(rewritten, (DataOutput) output); }
        }
        }
        structures.finish();
        int entityCount = verifySidecars(world, "entities", Path.of(args[9]), loaded.getDifficulty());
        verifySidecars(world, "poi", Path.of(args[10]), loaded.getDifficulty());
        int randomSequences = verifyRandomSequences(world);
        out.println("STRUCTURE_TYPES " + String.join(",", structureTypes));
        out.println("STRUCTURES " + structures.portalStarts + " " + structures.portalReferences + " "
                + structures.mineshaftStarts + " " + structures.mineshaftReferences);
        out.println("ENTITIES " + entityCount);
        out.println("RANDOM_SEQUENCES " + randomSequences);
        out.println("OK " + positions.size() + " " + Files.readAllLines(Path.of(args[9])).size() + " " + Files.readAllLines(Path.of(args[10])).size());
    }
}
