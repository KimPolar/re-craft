import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.serialization.DynamicOps;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.*;
import java.util.zip.ZipFile;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.*;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.TagKey;
import net.minecraft.tags.TagLoader;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.structures.RuinedPortalPiece;
import net.minecraft.world.level.levelgen.structure.templatesystem.*;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.ProtoChunkTicks;
import net.minecraft.world.ticks.ScheduledTick;
import net.minecraft.world.ticks.TickPriority;

/** Runs the actual 26.3 portal piece on a bounded, flat in-memory world. */
public class RuinedPortalPlacementOracle {
    static BlockState initial(BlockPos p) {
        if (p.getY() < 0 || p.getY() >= 48) return Blocks.VOID_AIR.defaultBlockState();
        return p.getY() < 8 ? Blocks.STONE.defaultBlockState() : Blocks.AIR.defaultBlockState();
    }

    static <T> LinkedHashSet<Holder<T>> resolveTag(ZipFile jar, String directory, Registry<T> registry,
            String name, Map<String, LinkedHashSet<Holder<T>>> resolved, Set<String> active) throws Exception {
        if (resolved.containsKey(name)) return resolved.get(name);
        if (!active.add(name)) throw new AssertionError("recursive tag " + name);
        var id = Identifier.parse(name);
        var entry = jar.getEntry("data/" + id.getNamespace() + "/tags/" + directory + "/" + id.getPath() + ".json");
        if (entry == null) throw new AssertionError("missing tag " + name);
        JsonObject json;
        try (var input = jar.getInputStream(entry);
                var reader = new java.io.InputStreamReader(input, StandardCharsets.UTF_8)) {
            json = JsonParser.parseReader(reader).getAsJsonObject();
        }
        var result = new LinkedHashSet<Holder<T>>();
        for (var value : json.getAsJsonArray("values")) {
            boolean required = true;
            String raw;
            if (value.isJsonPrimitive()) raw = value.getAsString();
            else {
                var object = value.getAsJsonObject();
                raw = object.get("id").getAsString();
                if (object.has("required")) required = object.get("required").getAsBoolean();
            }
            if (raw.startsWith("#")) {
                var nested = Identifier.parse(raw.substring(1));
                var nestedPath = "data/" + nested.getNamespace() + "/tags/" + directory + "/" + nested.getPath() + ".json";
                if (required || jar.getEntry(nestedPath) != null)
                    result.addAll(resolveTag(jar, directory, registry, nested.toString(), resolved, active));
            } else {
                var holder = registry.get(Identifier.parse(raw));
                if (holder.isEmpty() && required) throw new AssertionError("missing tag member " + raw);
                holder.ifPresent(result::add);
            }
        }
        active.remove(name);
        resolved.put(name, result);
        return result;
    }

    static <T> void bindTags(ZipFile jar, String directory, Registry<T> registry, String... names) throws Exception {
        var resolved = new LinkedHashMap<String, LinkedHashSet<Holder<T>>>();
        for (var name : names) resolveTag(jar, directory, registry, "minecraft:" + name, resolved, new HashSet<>());
        var tags = new LinkedHashMap<TagKey<T>, List<Holder<T>>>();
        resolved.forEach((name, values) -> tags.put(TagKey.create(registry.key(), Identifier.parse(name)), List.copyOf(values)));
        registry.prepareTagReload(new TagLoader.LoadResult<>(registry.key(), tags)).apply();
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var template = new StructureTemplate();
        try (var jar = new ZipFile(args[0]); var input = jar.getInputStream(
                jar.getEntry("data/minecraft/structure/ruined_portal/" + args[1] + ".nbt"))) {
            if (input == null) throw new AssertionError("missing portal template");
            bindTags(jar, "block", BuiltInRegistries.BLOCK, "stairs", "slabs", "walls", "wall_post_override",
                    "features_cannot_replace", "fences", "wooden_fences", "shulker_boxes",
                    "enables_bubble_column_drag_down", "enables_bubble_column_push_up");
            bindTags(jar, "fluid", BuiltInRegistries.FLUID, "water", "lava", "bubble_column_can_occupy");
            var nbt = NbtIo.readCompressed(input, NbtAccounter.unlimitedHeap());
            if (!nbt.getListOrEmpty("entities").isEmpty()) throw new AssertionError("unexpected template entities");
            template.load(BuiltInRegistries.BLOCK, nbt);
        }
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe)unsafeField.get(null);
        var manager = (StructureTemplateManager)unsafe.allocateInstance(StructureTemplateManager.class);
        var id = Identifier.withDefaultNamespace("ruined_portal/" + args[1]);
        var repository = StructureTemplateManager.class.getDeclaredField("structureRepository"); repository.setAccessible(true);
        repository.set(manager, new HashMap<>(Map.of(id, Optional.of(template))));
        var registries = new RegistryAccess.ImmutableRegistryAccess(List.of(BuiltInRegistries.BLOCK));
        var lookup = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        RegistryAccess access = new RegistryAccess() {
            public <E> Optional<Registry<E>> lookup(ResourceKey<? extends Registry<? extends E>> key) { return registries.lookup(key); }
            public java.util.stream.Stream<RegistryAccess.RegistryEntry<?>> registries() { return registries.registries(); }
            public <T> RegistryOps<T> createSerializationContext(DynamicOps<T> ops) { return lookup.createSerializationContext(ops); }
        };
        int style = Integer.parseInt(args[4]);
        var properties = new RuinedPortalPiece.Properties(false, style == 2 ? 0.0f : 0.8f,
                false, style == 1, style == 1, style == 2);
        var placement = style == 2 ? RuinedPortalPiece.VerticalPlacement.IN_NETHER : RuinedPortalPiece.VerticalPlacement.ON_LAND_SURFACE;
        var size = template.getSize();
        var piece = new RuinedPortalPiece(access, manager, new BlockPos(0, 8, 0), placement, properties, id, template,
                Rotation.valueOf(args[2]), Mirror.valueOf(args[3]), new BlockPos(size.getX() / 2, 0, size.getZ() / 2));
        var states = new HashMap<BlockPos, BlockState>();
        var entities = new HashMap<BlockPos, BlockEntity>();
        var blockTicks = new HashMap<ChunkPos, ProtoChunkTicks<Block>>();
        var fluidTicks = new HashMap<ChunkPos, ProtoChunkTicks<Fluid>>();
        var worldRandom = RandomSource.create(0);
        var attributes = EnvironmentAttributeSystem.builder().build();
        if (ChunkStatus.TERRAIN.heightmapsAfter().contains(Heightmap.Types.WORLD_SURFACE_WG)
                || ChunkStatus.TERRAIN.heightmapsAfter().contains(Heightmap.Types.OCEAN_FLOOR_WG))
            throw new AssertionError("terrain writes unexpectedly update worldgen heightmaps");
        var world = (WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class<?>[]{WorldGenLevel.class}, (proxy, method, a) -> switch (method.getName()) {
                case "holderLookup" -> BuiltInRegistries.BLOCK;
                case "registryAccess" -> access;
                case "getRandom" -> worldRandom;
                case "environmentAttributes" -> attributes;
                case "updateNeighborsAt" -> null;
                case "scheduleTick" -> {
                    var pos = ((BlockPos)a[0]).immutable();
                    var chunk = new ChunkPos(Math.floorDiv(pos.getX(), 16), Math.floorDiv(pos.getZ(), 16));
                    int delay = (int)a[2];
                    var priority = a.length == 4 ? (TickPriority)a[3] : TickPriority.NORMAL;
                    if (a[1] instanceof Fluid fluid)
                        fluidTicks.computeIfAbsent(chunk, ignored -> new ProtoChunkTicks<>())
                                .schedule(new ScheduledTick<>(fluid, pos, delay, priority, 0L));
                    else
                        blockTicks.computeIfAbsent(chunk, ignored -> new ProtoChunkTicks<>())
                                .schedule(new ScheduledTick<>((Block)a[1], pos, delay, priority, 0L));
                    yield null;
                }
                case "getMinY" -> 0;
                case "getMaxY" -> 48;
                case "getBlockState" -> states.getOrDefault((BlockPos)a[0], initial((BlockPos)a[0]));
                case "getFluidState" -> states.getOrDefault((BlockPos)a[0], initial((BlockPos)a[0])).getFluidState();
                case "getBlockEntity" -> entities.get((BlockPos)a[0]);
                case "getHeight" -> {
                    if (a == null || a.length == 0) yield 48;
                    var type = (Heightmap.Types)a[0];
                    if (type != Heightmap.Types.WORLD_SURFACE_WG && type != Heightmap.Types.OCEAN_FLOOR_WG)
                        throw new AssertionError("unexpected heightmap " + type);
                    // These maps were primed from flat terrain before FEATURES.
                    yield 8;
                }
                case "setBlock", "setBlockAndUpdate" -> {
                    var pos = ((BlockPos)a[0]).immutable(); var state = (BlockState)a[1];
                    if (pos.getY() < 0 || pos.getY() >= 48) yield false;
                    states.put(pos, state); entities.remove(pos);
                    if (state.getBlock() instanceof EntityBlock block) {
                        var entity = block.newBlockEntity(pos, state);
                        if (entity != null) entities.put(pos, entity);
                    }
                    yield true;
                }
                default -> throw new UnsupportedOperationException(method.toString());
            });
        var clip = new BoundingBox(-32, 0, -32, 31, 47, 31);
        var random = new WorldgenRandom(new XoroshiroRandomSource(Long.parseLong(args[5])));
        piece.postProcess(world, null, null, random, clip, new ChunkPos(0, 0), BlockPos.ZERO);
        for (var entry : states.entrySet()) {
            var pos = entry.getKey(); var state = entry.getValue();
            if (state.equals(initial(pos))) continue;
            var propertiesJson = new JsonObject();
            state.getValues().forEach(value -> propertiesJson.addProperty(value.property().getName(), value.valueName()));
            out.printf("BLOCK\t%d\t%d\t%d\t%s\t%s%n", pos.getX(), pos.getY(), pos.getZ(),
                    BuiltInRegistries.BLOCK.getKey(state.getBlock()), propertiesJson);
        }
        int index = 0;
        for (var entry : entities.entrySet()) {
            var pos = entry.getKey(); String filename = "portal-entity-" + index++ + ".nbt";
            NbtIo.write(entry.getValue().saveWithFullMetadata(lookup), Path.of(args[6], filename));
            out.printf("ENTITY\t%d\t%d\t%d\t%s%n", pos.getX(), pos.getY(), pos.getZ(), filename);
        }
        for (var ticks : blockTicks.values()) for (var tick : ticks.pack(0)) {
            var pos = tick.pos();
            out.printf("BTICK\t%d\t%d\t%d\t%s\t%d\t%d%n", pos.getX(), pos.getY(), pos.getZ(),
                    BuiltInRegistries.BLOCK.getKey(tick.type()), tick.delay(), tick.priority().getValue());
        }
        for (var ticks : fluidTicks.values()) for (var tick : ticks.pack(0)) {
            var pos = tick.pos();
            out.printf("FTICK\t%d\t%d\t%d\t%s\t%d\t%d%n", pos.getX(), pos.getY(), pos.getZ(),
                    BuiltInRegistries.FLUID.getKey(tick.type()), tick.delay(), tick.priority().getValue());
        }
        out.printf("CLIP\t%d\t%d\t%d\t%d\t%d\t%d%n", clip.minX(), clip.minY(), clip.minZ(), clip.maxX(), clip.maxY(), clip.maxZ());
        out.printf("RANDOM\t%d%n", random.nextLong());
    }
}
