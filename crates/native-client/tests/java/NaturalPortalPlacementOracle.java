import com.google.gson.*;
import com.mojang.serialization.DynamicOps;
import java.io.*;
import java.lang.reflect.Proxy;
import java.nio.file.*;
import java.util.*;
import java.util.zip.ZipFile;
import net.minecraft.SharedConstants;
import net.minecraft.commands.arguments.blocks.BlockStateParser;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.*;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.structures.RuinedPortalPiece;
import net.minecraft.world.level.levelgen.structure.templatesystem.*;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.*;

/** Replay Java's portal piece on the captured pre-placement terrain. */
public class NaturalPortalPlacementOracle {
    static int integer(JsonArray a, int index) { return a.get(index).getAsInt(); }
    static BlockPos position(JsonArray a) { return new BlockPos(integer(a, 0), integer(a, 1), integer(a, 2)); }
    static ChunkPos chunk(BlockPos p) { return new ChunkPos(Math.floorDiv(p.getX(), 16), Math.floorDiv(p.getZ(), 16)); }

    static final class Terrain {
        final int minY, height;
        final BlockState[] palette;
        final Map<ChunkPos, Map<Integer, int[]>> chunks = new HashMap<>();
        final Map<BlockPos, BlockState> changes = new HashMap<>();
        final Map<ChunkPos, int[]> surface = new HashMap<>(), ocean = new HashMap<>();
        final Set<ChunkPos> writable = new HashSet<>();
        final Map<BlockPos, BlockEntity> entities = new HashMap<>();
        final Map<ChunkPos, ProtoChunkTicks<Block>> blocks = new HashMap<>();
        final Map<ChunkPos, ProtoChunkTicks<Fluid>> fluids = new HashMap<>();

        Terrain(Path path, JsonObject input) throws Exception {
            try (var data = new DataInputStream(new BufferedInputStream(Files.newInputStream(path)))) {
                if (data.readInt() != 0x50525431) throw new AssertionError("wrong captured terrain format");
                minY = data.readInt(); height = data.readInt();
                palette = new BlockState[data.readInt()];
                for (int i = 0; i < palette.length; i++)
                    palette[i] = BlockStateParser.parseForBlock(BuiltInRegistries.BLOCK, data.readUTF(), true).blockState();
                int count = data.readInt();
                for (int i = 0; i < count; i++) {
                    var pos = new ChunkPos(data.readInt(), data.readInt());
                    var sections = new HashMap<Integer, int[]>();
                    for (int n = data.readInt(); n > 0; n--) {
                        int y = data.readInt(); var states = new int[4096];
                        for (int j = 0; j < states.length; j++) {
                            states[j] = data.readUnsignedShort();
                            if (states[j] >= palette.length) throw new AssertionError("bad palette index");
                        }
                        if (sections.put(y, states) != null) throw new AssertionError("duplicate section");
                    }
                    if (chunks.put(pos, sections) != null) throw new AssertionError("duplicate chunk");
                }
                if (data.read() != -1) throw new AssertionError("trailing captured terrain");
            }
            for (var element : input.getAsJsonArray("writable")) {
                var p = element.getAsJsonArray();
                if (!writable.add(new ChunkPos(integer(p, 0), integer(p, 1)))) throw new AssertionError("duplicate writable chunk");
            }
            loadHeights(input.getAsJsonArray("surface_heights"), surface);
            loadHeights(input.getAsJsonArray("ocean_heights"), ocean);
            for (var element : input.getAsJsonArray("block_ticks")) {
                var tick = element.getAsJsonArray(); var pos = new BlockPos(integer(tick, 1), integer(tick, 2), integer(tick, 3));
                var block = BuiltInRegistries.BLOCK.getValue(Identifier.parse(tick.get(0).getAsString()));
                if (block == null) throw new AssertionError("unknown block tick");
                blocks.computeIfAbsent(chunk(pos), ignored -> new ProtoChunkTicks<>()).schedule(
                    new ScheduledTick<>(block, pos, 0L, TickPriority.byValue(integer(tick, 5)), 0L));
                if (integer(tick, 4) != 0) throw new AssertionError("non-proto block tick");
            }
            for (var element : input.getAsJsonArray("fluid_ticks")) {
                var tick = element.getAsJsonArray(); var pos = new BlockPos(integer(tick, 1), integer(tick, 2), integer(tick, 3));
                var fluid = BuiltInRegistries.FLUID.getValue(Identifier.parse(tick.get(0).getAsString()));
                if (fluid == null) throw new AssertionError("unknown fluid tick");
                fluids.computeIfAbsent(chunk(pos), ignored -> new ProtoChunkTicks<>()).schedule(
                    new ScheduledTick<>(fluid, pos, 0L, TickPriority.byValue(integer(tick, 5)), 0L));
                if (integer(tick, 4) != 0) throw new AssertionError("non-proto fluid tick");
            }
        }

        static void loadHeights(JsonArray values, Map<ChunkPos, int[]> target) {
            for (var element : values) {
                var row = element.getAsJsonArray(); var pos = new ChunkPos(integer(row, 0), integer(row, 1));
                var source = row.get(2).getAsJsonArray();
                if (source.size() != 256) throw new AssertionError("bad heightmap length");
                var heights = new int[256]; for (int i = 0; i < 256; i++) heights[i] = integer(source, i);
                if (target.put(pos, heights) != null) throw new AssertionError("duplicate heightmap");
            }
        }

        BlockState baseline(BlockPos p) {
            if (p.getY() < minY || p.getY() >= minY + height) return Blocks.VOID_AIR.defaultBlockState();
            var sections = chunks.get(chunk(p));
            if (sections == null) throw new AssertionError("uncaptured chunk at " + p);
            var states = sections.get(Math.floorDiv(p.getY(), 16));
            if (states == null) throw new AssertionError("uncaptured section at " + p);
            int index = Math.floorMod(p.getX(), 16) + Math.floorMod(p.getZ(), 16) * 16 + Math.floorMod(p.getY(), 16) * 256;
            return palette[states[index]];
        }
        BlockState state(BlockPos p) { return changes.getOrDefault(p, baseline(p)); }

        void prime(ChunkPos chunk, boolean wantSurface, boolean wantOcean) {
            boolean needSurface = wantSurface && !surface.containsKey(chunk);
            boolean needOcean = wantOcean && !ocean.containsKey(chunk);
            if (!needSurface && !needOcean) return;
            var s = new int[256]; var o = new int[256];
            Arrays.fill(s, minY); Arrays.fill(o, minY);
            for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++) {
                boolean findSurface = needSurface, findOcean = needOcean;
                for (int y = minY + height - 1; y >= minY && (findSurface || findOcean); y--) {
                    var state = state(new BlockPos(chunk.x() * 16 + x, y, chunk.z() * 16 + z));
                    if (findSurface && Heightmap.Types.WORLD_SURFACE_WG.isOpaque().test(state)) { s[x + z * 16] = y + 1; findSurface = false; }
                    if (findOcean && Heightmap.Types.OCEAN_FLOOR_WG.isOpaque().test(state)) { o[x + z * 16] = y + 1; findOcean = false; }
                }
            }
            if (needSurface) surface.put(chunk, s);
            if (needOcean) ocean.put(chunk, o);
        }

        boolean sectionHasOnlyAir(BlockPos p) {
            int x0 = Math.floorDiv(p.getX(), 16) * 16, y0 = Math.floorDiv(p.getY(), 16) * 16, z0 = Math.floorDiv(p.getZ(), 16) * 16;
            for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                if (!state(new BlockPos(x0 + x, y0 + y, z0 + z)).isAir()) return false;
            return true;
        }

        boolean set(BlockPos raw, BlockState state) {
            var pos = raw.immutable(); var chunk = chunk(pos);
            if (pos.getY() < minY || pos.getY() >= minY + height || !writable.contains(chunk)) return false;
            if (state == Blocks.AIR.defaultBlockState() && sectionHasOnlyAir(pos)) return true;
            prime(chunk, true, true);
            var before = state(pos);
            changes.put(pos, state);
            if (before.getBlock() != state.getBlock()) {
                entities.remove(pos);
                if (state.getBlock() instanceof EntityBlock block) {
                    var entity = block.newBlockEntity(pos, state);
                    if (entity != null) entities.put(pos, entity);
                }
            }
            return true;
        }

        void schedule(BlockPos raw, Object type, int delay, TickPriority priority) {
            var pos = raw.immutable(); var key = chunk(pos);
            if (!chunks.containsKey(key)) throw new AssertionError("tick in uncaptured chunk " + pos);
            if (type instanceof Fluid fluid)
                fluids.computeIfAbsent(key, ignored -> new ProtoChunkTicks<>()).schedule(new ScheduledTick<>(fluid, pos, delay, priority, 0L));
            else
                blocks.computeIfAbsent(key, ignored -> new ProtoChunkTicks<>()).schedule(new ScheduledTick<>((Block)type, pos, delay, priority, 0L));
        }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var input = JsonParser.parseReader(Files.newBufferedReader(Path.of(args[1]))).getAsJsonObject();
        var id = Identifier.parse(input.get("template").getAsString());
        var template = new StructureTemplate();
        try (var jar = new ZipFile(args[0]); var stream = jar.getInputStream(jar.getEntry("data/" + id.getNamespace() + "/structure/" + id.getPath() + ".nbt"))) {
            if (stream == null) throw new AssertionError("portal template missing");
            RuinedPortalPlacementOracle.bindTags(jar, "block", BuiltInRegistries.BLOCK, "stairs", "slabs", "walls", "wall_post_override",
                "features_cannot_replace", "fences", "wooden_fences", "shulker_boxes", "blocks_motion_in_heightmap",
                "enables_bubble_column_drag_down", "enables_bubble_column_push_up");
            RuinedPortalPlacementOracle.bindTags(jar, "fluid", BuiltInRegistries.FLUID, "water", "lava", "bubble_column_can_occupy");
            var nbt = NbtIo.readCompressed(stream, NbtAccounter.unlimitedHeap());
            if (!nbt.getListOrEmpty("entities").isEmpty()) throw new AssertionError("unexpected template entities");
            template.load(BuiltInRegistries.BLOCK, nbt);
        }
        var terrain = new Terrain(Path.of(args[2]), input);
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe)unsafeField.get(null);
        var manager = (StructureTemplateManager)unsafe.allocateInstance(StructureTemplateManager.class);
        var repository = StructureTemplateManager.class.getDeclaredField("structureRepository"); repository.setAccessible(true);
        repository.set(manager, new HashMap<>(Map.of(id, Optional.of(template))));
        var registries = new RegistryAccess.ImmutableRegistryAccess(List.of(BuiltInRegistries.BLOCK));
        var lookup = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        RegistryAccess access = new RegistryAccess() {
            public <E> Optional<Registry<E>> lookup(ResourceKey<? extends Registry<? extends E>> key) { return registries.lookup(key); }
            public java.util.stream.Stream<RegistryAccess.RegistryEntry<?>> registries() { return registries.registries(); }
            public <T> RegistryOps<T> createSerializationContext(DynamicOps<T> ops) { return lookup.createSerializationContext(ops); }
        };
        var properties = input.getAsJsonObject("properties");
        var portalProperties = new RuinedPortalPiece.Properties(properties.get("cold").getAsBoolean(), properties.get("mossiness").getAsFloat(),
            properties.get("air_pocket").getAsBoolean(), properties.get("overgrown").getAsBoolean(), properties.get("vines").getAsBoolean(),
            properties.get("blackstone").getAsBoolean());
        var size = template.getSize();
        var piece = new RuinedPortalPiece(access, manager, position(input.getAsJsonArray("position")),
            RuinedPortalPiece.VerticalPlacement.valueOf(input.get("placement").getAsString()), portalProperties, id, template,
            Rotation.valueOf(input.get("rotation").getAsString()), Mirror.valueOf(input.get("mirror").getAsString()),
            new BlockPos(size.getX() / 2, 0, size.getZ() / 2));
        var worldRandom = RandomSource.create(0);
        var attributes = EnvironmentAttributeSystem.builder().build();
        var world = (WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(), new Class<?>[]{WorldGenLevel.class},
            (proxy, method, a) -> switch (method.getName()) {
                case "holderLookup" -> BuiltInRegistries.BLOCK;
                case "registryAccess" -> access;
                case "getRandom" -> worldRandom;
                case "environmentAttributes" -> attributes;
                case "isClientSide" -> false;
                case "updateNeighborsAt" -> null;
                case "getMinY" -> terrain.minY;
                case "getMaxY" -> terrain.minY + terrain.height;
                case "getBlockState" -> terrain.state((BlockPos)a[0]);
                case "getFluidState" -> terrain.state((BlockPos)a[0]).getFluidState();
                case "getBlockEntity" -> {
                    var pos = (BlockPos)a[0]; var entity = terrain.entities.get(pos);
                    if (entity == null && terrain.baseline(pos).getBlock() instanceof EntityBlock)
                        throw new AssertionError("uncaptured existing block entity at " + pos);
                    yield entity;
                }
                case "getHeight" -> {
                    if (a == null || a.length == 0) yield terrain.height;
                    var type = (Heightmap.Types)a[0]; int x = (int)a[1], z = (int)a[2];
                    var chunk = new ChunkPos(Math.floorDiv(x, 16), Math.floorDiv(z, 16));
                    if (type == Heightmap.Types.WORLD_SURFACE_WG) {
                        terrain.prime(chunk, true, false);
                        yield terrain.surface.get(chunk)[Math.floorMod(x, 16) + Math.floorMod(z, 16) * 16];
                    }
                    if (type == Heightmap.Types.OCEAN_FLOOR_WG) {
                        terrain.prime(chunk, false, true);
                        yield terrain.ocean.get(chunk)[Math.floorMod(x, 16) + Math.floorMod(z, 16) * 16];
                    }
                    throw new AssertionError("unexpected heightmap " + type);
                }
                case "setBlock", "setBlockAndUpdate" -> terrain.set((BlockPos)a[0], (BlockState)a[1]);
                case "scheduleTick" -> {
                    terrain.schedule((BlockPos)a[0], a[1], (int)a[2], a.length == 4 ? (TickPriority)a[3] : TickPriority.NORMAL);
                    yield null;
                }
                default -> throw new UnsupportedOperationException(method.toString());
            });
        var box = input.getAsJsonArray("clip");
        var clip = new BoundingBox(integer(box, 0), integer(box, 1), integer(box, 2), integer(box, 3), integer(box, 4), integer(box, 5));
        var random = new WorldgenRandom(new XoroshiroRandomSource(input.get("seed").getAsLong()));
        piece.postProcess(world, null, null, random, clip, new ChunkPos(Math.floorDiv(clip.minX(), 16), Math.floorDiv(clip.minZ(), 16)), BlockPos.ZERO);
        for (var entry : terrain.changes.entrySet()) {
            var pos = entry.getKey(); var state = entry.getValue();
            if (state.equals(terrain.baseline(pos))) continue;
            var values = new JsonObject(); state.getValues().forEach(value -> values.addProperty(value.property().getName(), value.valueName()));
            out.printf("BLOCK\t%d\t%d\t%d\t%s\t%s%n", pos.getX(), pos.getY(), pos.getZ(), BuiltInRegistries.BLOCK.getKey(state.getBlock()), values);
        }
        int entityIndex = 0;
        for (var entry : terrain.entities.entrySet()) {
            var pos = entry.getKey(); var filename = "natural-entity-" + entityIndex++ + ".nbt";
            NbtIo.write(entry.getValue().saveWithFullMetadata(lookup), Path.of(args[3], filename));
            out.printf("ENTITY\t%d\t%d\t%d\t%s%n", pos.getX(), pos.getY(), pos.getZ(), filename);
        }
        for (var ticks : terrain.blocks.values()) for (var tick : ticks.pack(0)) {
            var pos = tick.pos(); out.printf("BTICK\t%d\t%d\t%d\t%s\t%d\t%d%n", pos.getX(), pos.getY(), pos.getZ(),
                BuiltInRegistries.BLOCK.getKey(tick.type()), tick.delay(), tick.priority().getValue());
        }
        for (var ticks : terrain.fluids.values()) for (var tick : ticks.pack(0)) {
            var pos = tick.pos(); out.printf("FTICK\t%d\t%d\t%d\t%s\t%d\t%d%n", pos.getX(), pos.getY(), pos.getZ(),
                BuiltInRegistries.FLUID.getKey(tick.type()), tick.delay(), tick.priority().getValue());
        }
        out.printf("RANDOM\t%d%n", random.nextLong());
    }
}
