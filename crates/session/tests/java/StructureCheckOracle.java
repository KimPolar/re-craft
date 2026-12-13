import com.mojang.serialization.Lifecycle;
import com.mojang.serialization.MapCodec;
import it.unimi.dsi.fastutil.longs.Long2BooleanMap;
import it.unimi.dsi.fastutil.longs.Long2BooleanOpenHashMap;
import it.unimi.dsi.fastutil.longs.Long2ObjectMap;
import it.unimi.dsi.fastutil.longs.Long2ObjectOpenHashMap;
import it.unimi.dsi.fastutil.longs.LongOpenHashSet;
import it.unimi.dsi.fastutil.longs.LongSet;
import it.unimi.dsi.fastutil.objects.Object2IntMap;
import java.lang.reflect.Field;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import net.minecraft.SharedConstants;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.RegistrationInfo;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.IntTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkGeneratorStructureState;
import net.minecraft.world.level.levelgen.structure.Structure;
import net.minecraft.world.level.levelgen.structure.StructureCheck;
import net.minecraft.world.level.levelgen.structure.StructurePiece;
import net.minecraft.world.level.levelgen.structure.StructureStart;
import net.minecraft.world.level.levelgen.structure.pieces.PiecesContainer;
import net.minecraft.world.level.levelgen.structure.placement.StructurePlacement;
import net.minecraft.world.level.levelgen.structure.structures.BuriedTreasurePieces;
import net.minecraft.world.level.levelgen.structure.structures.BuriedTreasureStructure;
import sun.misc.Unsafe;

public class StructureCheckOracle {
    static Unsafe unsafe;

    static void set(Object target, String name, Object value) throws Exception {
        Field field = StructureCheck.class.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    static StructureStart start(Structure structure, ChunkPos pos, int refs, boolean valid)
            throws Exception {
        List<StructurePiece> pieces = valid
                ? List.of((StructurePiece)unsafe.allocateInstance(BuriedTreasurePieces.BuriedTreasurePiece.class))
                : List.of();
        return new StructureStart(structure, pos, refs, new PiecesContainer(pieces));
    }

    static String query(StructureCheck cache, ChunkPos pos, Structure structure, boolean skip) {
        return cache.checkStart(pos, structure, null, skip).name();
    }

    static CompoundTag startTag(String id, Integer references) {
        CompoundTag tag = new CompoundTag();
        if (id != null) tag.putString("id", id);
        if (references != null) tag.putInt("references", references);
        return tag;
    }

    static void actualChunk(Path path) throws Exception {
        var lookup = VanillaRegistries.createWorldLookup();
        var registry = new MappedRegistry<Structure>(Registries.STRUCTURE, Lifecycle.stable());
        lookup.lookupOrThrow(Registries.STRUCTURE).listElements()
                .forEach(holder -> registry.register(holder.key(), holder.value(), RegistrationInfo.BUILT_IN));
        registry.freeze();
        StructureCheck cache = (StructureCheck)unsafe.allocateInstance(StructureCheck.class);
        set(cache, "registryAccess", new RegistryAccess.ImmutableRegistryAccess(List.of(registry)));
        var load = StructureCheck.class.getDeclaredMethod("loadStructures", CompoundTag.class);
        load.setAccessible(true);
        @SuppressWarnings("unchecked")
        Object2IntMap<Structure> starts = (Object2IntMap<Structure>)load.invoke(cache, NbtIo.read(path));
        if (starts == null) throw new AssertionError("fixture has no structure starts field");
        var sorted = new TreeMap<String, Integer>();
        starts.object2IntEntrySet().forEach(entry -> {
            Identifier id = registry.getKey(entry.getKey());
            if (id == null) throw new AssertionError("unknown loaded structure");
            sorted.put(id.toString(), entry.getIntValue());
        });
        var values = new java.util.StringJoiner(",");
        sorted.forEach((id, refs) -> values.add(id + "=" + refs));
        System.out.println("BEGIN_RESULT");
        System.out.println("actual|" + values);
        System.out.println("END_RESULT");
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (Unsafe)unsafeField.get(null);
        if (args.length == 1) {
            actualChunk(Path.of(args[0]));
            return;
        }

        Structure a = (Structure)unsafe.allocateInstance(BuriedTreasureStructure.class);
        Structure b = (Structure)unsafe.allocateInstance(BuriedTreasureStructure.class);
        Structure c = (Structure)unsafe.allocateInstance(BuriedTreasureStructure.class);
        Structure d = (Structure)unsafe.allocateInstance(BuriedTreasureStructure.class);
        Structure e = (Structure)unsafe.allocateInstance(BuriedTreasureStructure.class);
        var registry = new MappedRegistry<Structure>(Registries.STRUCTURE, Lifecycle.stable());
        Registry.register(registry, Identifier.parse("test:a"), a);
        Registry.register(registry, Identifier.parse("test:b"), b);
        Registry.register(registry, Identifier.parse("test:c"), c);
        Registry.register(registry, Identifier.parse("test:a//b"), d);
        Registry.register(registry, Identifier.parse("test:"), e);
        registry.freeze();
        var access = new RegistryAccess.ImmutableRegistryAccess(List.of(registry));

        StructureCheck cache = (StructureCheck)unsafe.allocateInstance(StructureCheck.class);
        Long2ObjectMap<Object2IntMap<Structure>> loaded = new Long2ObjectOpenHashMap<>();
        Map<Structure, Long2BooleanMap> features = new HashMap<>();
        LongSet missing = new LongOpenHashSet();
        set(cache, "registryAccess", access);
        set(cache, "loadedChunks", loaded);
        set(cache, "featureChecks", features);
        set(cache, "chunksWithoutStartsInStorage", missing);

        ChunkPos pos = new ChunkPos(-3, 7);
        ChunkPos other = new ChunkPos(4, -8);
        Long2BooleanMap aChecks = new Long2BooleanOpenHashMap();
        Long2BooleanMap bChecks = new Long2BooleanOpenHashMap();
        aChecks.put(pos.pack(), true);
        aChecks.put(other.pack(), false);
        bChecks.put(pos.pack(), false);
        features.put(a, aChecks);
        features.put(b, bChecks);
        missing.add(pos.pack());
        missing.add(other.pack());
        cache.onStructureLoad(pos, Map.of(a, start(a, pos, 0, true), b, start(b, pos, 2, true),
                c, start(c, pos, 9, false)));
        System.out.println("BEGIN_RESULT");
        System.out.println("load|" + loaded.get(pos.pack()).size() + "|" + missing.contains(pos.pack())
                + "|" + missing.contains(other.pack()) + "|" + aChecks.size() + "|" + bChecks.size()
                + "|" + query(cache, pos, a, false) + "|" + query(cache, pos, a, true)
                + "|" + query(cache, pos, b, false) + "|" + query(cache, pos, b, true)
                + "|" + query(cache, pos, c, false));
        cache.incrementReference(pos, a);
        cache.incrementReference(pos, c);
        System.out.println("increment|" + loaded.get(pos.pack()).getInt(a) + "|"
                + loaded.get(pos.pack()).getInt(c) + "|" + query(cache, pos, a, true)
                + "|" + query(cache, pos, c, false) + "|" + query(cache, pos, c, true));
        cache.onStructureLoad(pos, Map.of(a, start(a, pos, -1, true),
                b, start(b, pos, Integer.MAX_VALUE, true), c, StructureStart.INVALID_START));
        cache.incrementReference(pos, b);
        System.out.println("replace|" + loaded.get(pos.pack()).size() + "|"
                + loaded.get(pos.pack()).getInt(b) + "|" + query(cache, pos, a, false)
                + "|" + query(cache, pos, b, false) + "|" + query(cache, pos, b, true)
                + "|" + query(cache, pos, c, false));

        ChunkPos cached = new ChunkPos(17, -11);
        missing.add(cached.pack());
        aChecks.put(cached.pack(), true);
        final int[] calls = {0};
        StructurePlacement placement = new StructurePlacement() {
            public boolean isStructureChunk(ChunkGeneratorStructureState state, int x, int z) { return false; }
            public boolean applyAdditionalChunkRestrictions(int x, int z, long seed) { calls[0]++; return true; }
            public MapCodec<? extends StructurePlacement> codec() { return null; }
        };
        var predicted = cache.checkStart(cached, a, placement, false);
        cache.incrementReference(cached, b);
        System.out.println("predicted|" + predicted + "|" + calls[0] + "|"
                + missing.contains(cached.pack()) + "|" + aChecks.containsKey(cached.pack())
                + "|" + query(cache, cached, b, false) + "|" + query(cache, cached, b, true));

        var loadStructures = StructureCheck.class.getDeclaredMethod("loadStructures", CompoundTag.class);
        loadStructures.setAccessible(true);
        CompoundTag absent = new CompoundTag();
        System.out.println("missing|" + (loadStructures.invoke(cache, absent) == null));
        CompoundTag starts = new CompoundTag();
        starts.put("test:a", startTag("test:a", -2));
        starts.put("test:b", startTag("INVALID", 7));
        starts.put("test:c", startTag(null, null));
        starts.put("test:a//b", startTag("test:a//b", 9));
        starts.put("test:", startTag("test:", 11));
        starts.put("test:unknown", startTag("test:unknown", 4));
        starts.put("Bad Name", startTag("whatever", 5));
        starts.put("test:other", IntTag.valueOf(42));
        CompoundTag structures = new CompoundTag();
        structures.put("starts", starts);
        CompoundTag document = new CompoundTag();
        document.put("structures", structures);
        @SuppressWarnings("unchecked")
        Object2IntMap<Structure> scanned = (Object2IntMap<Structure>)loadStructures.invoke(cache, document);
        System.out.println("scan|" + scanned.size() + "|" + scanned.getInt(a) + "|"
                + scanned.getOrDefault(b, -99) + "|" + scanned.getInt(c)
                + "|" + scanned.getInt(d) + "|" + scanned.getInt(e));
        System.out.println("END_RESULT");
    }
}
