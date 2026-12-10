import com.mojang.serialization.Lifecycle;
import java.lang.reflect.*;
import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.tags.TagLoader;
import net.minecraft.world.level.validation.DirectoryValidator;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.entity.boss.enderdragon.EndCrystal;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.WorldGenContext;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blending.Blender;
import net.minecraft.world.level.levelgen.densityfunction.DensityVolume;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.DataPackConfig;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.WorldGenTickAccess;

/** Run vanilla FEATURES steps over independently generated protochunks.
 * The proxy deliberately rejects unsupported world callbacks; this fixture
 * does not start a server, place structures, or claim complete world support.
 */
public class IndependentDecorationOracle {
    static class OracleLevel extends ServerLevel {
        RegistryAccess registries;
        OracleLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public int getNextEntityId() { return 1; }
        @Override public RegistryAccess registryAccess() { return registries; }
    }
    static final IdentityHashMap<BlockState, Integer> palette = new IdentityHashMap<>();
    // These inherited implementations only derive height, block, or tick
    // operations from the explicitly handled world callbacks below.
    static final Set<String> supportedDefaults = Set.of(
            "getMinSectionY", "getMaxSectionY", "getSectionIndex", "getSectionIndexFromSectionY",
            "getSectionsCount", "getMaxY", "isOutsideBuildHeight", "isInsideBuildHeight", "isEmptyBlock", "isWaterAt",
            "setBlockAndUpdate", "getHeightmapPos", "scheduleTick", "createTick");
    static java.io.PrintStream output;
    static RegistryAccess oracleRegistries;

    static Method method(String name) {
        var method = Arrays.stream(NoiseBasedChunkGenerator.class.getDeclaredMethods())
                .filter(candidate -> candidate.getName().equals(name)).findFirst().orElseThrow();
        method.setAccessible(true);
        return method;
    }
    static void setField(Object owner, String name, Object value) throws ReflectiveOperationException {
        Class<?> type = owner.getClass();
        java.lang.reflect.Field field = null;
        while (type != null && field == null) {
            try { field = type.getDeclaredField(name); }
            catch (NoSuchFieldException ignored) { type = type.getSuperclass(); }
        }
        if (field == null) throw new NoSuchFieldException(name);
        field.setAccessible(true);
        field.set(owner, value);
    }
    static <T> Registry<T> copyRegistry(HolderLookup.Provider lookup, ResourceKey<? extends Registry<T>> key) {
        var result = new MappedRegistry<T>(key, Lifecycle.stable());
        lookup.lookupOrThrow(key).listElements().forEach(h -> result.register(h.key(), h.value(), RegistrationInfo.BUILT_IN));
        return result.freeze();
    }
    static <T> void loadTags(MultiPackResourceManager manager, Registry<T> registry,
                             ResourceKey<? extends Registry<T>> key) {
        TagLoader.ElementLookup<Holder<T>> elements = (id, required) ->
                registry.get(ResourceKey.create(key, id)).map(holder -> (Holder<T>) holder);
        var tags = TagLoader.loadTagsForRegistry(manager, key, elements);
        ((MappedRegistry<T>) registry).prepareTagReload(new TagLoader.LoadResult<>(key, tags)).apply();
    }

    static ChunkPos chunk(BlockPos pos) {
        return new ChunkPos(Math.floorDiv(pos.getX(), 16), Math.floorDiv(pos.getZ(), 16));
    }

    static String key(BlockState state) {
        var values = new TreeMap<String, String>();
        state.getValues().forEach(value -> values.put(value.property().getName(), value.valueName()));
        var result = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        values.forEach((name, value) -> result.append(name).append('=').append(value).append(';'));
        return result.toString();
    }

    static int index(BlockState state) {
        var known = palette.get(state);
        if (known != null) return known;
        int next = palette.size();
        palette.put(state, next);
        output.println("L " + next + " " + key(state));
        return next;
    }

    static void dump(String phase, Map<ChunkPos, ProtoChunk> chunks, int min, int height) {
        var pos = new BlockPos.MutableBlockPos();
        for (var c : chunks.values()) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++) {
            var values = new StringBuilder();
            for (int y = min; y < min + height; y++) {
                var state = c.getBlockState(pos.set(c.getPos().getBlockX(x), y, c.getPos().getBlockZ(z)));
                if (y > min) values.append(',');
                values.append(index(state));
            }
            output.println("P " + phase + " " + c.getPos().x() + " " + c.getPos().z() + " " + x + " " + z + " " + values);
        }
        for (var c : chunks.values()) {
            for (int z = 0; z < 4; z++) for (int x = 0; x < 4; x++) {
                var biomes = new StringBuilder();
                for (int y = min; y < min + height; y += 4) {
                    var biome = c.getNoiseBiome(c.getPos().x() * 4 + x, Math.floorDiv(y, 4), c.getPos().z() * 4 + z);
                    if (y > min) biomes.append(',');
                    biomes.append(biome.unwrapKey().orElseThrow().identifier());
                }
                output.println("Q " + phase + " " + c.getPos().x() + " " + c.getPos().z() + " " + x + " " + z + " " + biomes);
            }
            var marks = c.getPostProcessing();
            for (int section = 0; section < marks.length; section++) {
                var line = new StringBuilder("M ").append(phase).append(' ').append(c.getPos().x()).append(' ')
                        .append(c.getPos().z()).append(' ').append(section);
                if (marks[section] != null) for (short mark : marks[section]) line.append(' ').append(mark);
                output.println(line);
            }
            var ticks = c.getTicksForSerialization(0);
            for (var tick : ticks.blocks()) {
                var p = tick.pos();
                output.printf("T %s %d %d B %s %d %d %d %d %d%n", phase, c.getPos().x(), c.getPos().z(),
                        BuiltInRegistries.BLOCK.getKey(tick.type()), p.getX(), p.getY(), p.getZ(), tick.delay(), tick.priority().getValue());
            }
            for (var tick : ticks.fluids()) {
                var p = tick.pos();
                output.printf("T %s %d %d F %s %d %d %d %d %d%n", phase, c.getPos().x(), c.getPos().z(),
                        BuiltInRegistries.FLUID.getKey(tick.type()), p.getX(), p.getY(), p.getZ(), tick.delay(), tick.priority().getValue());
            }
            for (var entity : c.getEntities()) {
                var comparable = entity.copy();
                comparable.remove("UUID");
                output.printf("E %s %d %d %s%n", phase, c.getPos().x(), c.getPos().z(), comparable);
            }
            for (var blockEntityPos : c.getBlockEntitiesPos()) {
                var data = c.getBlockEntityNbtForSaving(blockEntityPos, oracleRegistries);
                if (data == null) throw new AssertionError("missing block entity " + blockEntityPos);
                output.printf("G %s %d %d %s%n", phase, c.getPos().x(), c.getPos().z(), data);
            }
        }
    }
    public static void main(String[] args) throws Exception {
        output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var dimension = switch (args[1]) {
            case "overworld" -> LevelStem.OVERWORLD;
            case "nether" -> LevelStem.NETHER;
            case "end" -> LevelStem.END;
            default -> throw new IllegalArgumentException("unknown dimension " + args[1]);
        };
        long seed = Long.parseLong(args[2]);
        int cx = Integer.parseInt(args[3]), cz = Integer.parseInt(args[4]);
        var center = new ChunkPos(cx, cz);
        int biomeCount = Integer.parseInt(args[5]);
        int index = 6;
        var biomeOrder = new ArrayList<ChunkPos>();
        for (int n = 0; n < biomeCount; n++)
            biomeOrder.add(new ChunkPos(Integer.parseInt(args[index++]), Integer.parseInt(args[index++])));
        int featureCount = Integer.parseInt(args[index++]);
        var order = new ArrayList<ChunkPos>();
        for (int n = 0; n < featureCount; n++)
            order.add(new ChunkPos(Integer.parseInt(args[index++]), Integer.parseInt(args[index++])));
        if (index != args.length || (featureCount != 1 && featureCount != 9))
            throw new IllegalArgumentException("invalid generation order");
        int radius = featureCount == 1 ? 1 : 2;
        int biomeRadius = radius + 1;
        if (biomeOrder.size() != (biomeRadius * 2 + 1) * (biomeRadius * 2 + 1)
                || new HashSet<>(biomeOrder).size() != biomeOrder.size()
                || new HashSet<>(order).size() != featureCount
                || biomeOrder.stream().anyMatch(pos -> Math.abs(pos.x() - cx) > biomeRadius || Math.abs(pos.z() - cz) > biomeRadius)
                || order.stream().anyMatch(pos -> Math.abs(pos.x() - cx) > 1 || Math.abs(pos.z() - cz) > 1)
                || (featureCount == 1 && !order.get(0).equals(center)))
            throw new IllegalArgumentException("invalid generation positions");
        var repo = ServerPacksSource.createPackRepository(Path.of(args[0]), new DirectoryValidator(path -> false));
        MinecraftServer.configurePackRepository(repo,
                new WorldDataConfiguration(new DataPackConfig(List.of("vanilla"), List.of()), FeatureFlags.DEFAULT_FLAGS),
                false, false);
        try (var packs = new MultiPackResourceManager(PackType.SERVER_DATA, repo.openAllSelected())) {
            loadTags(packs, BuiltInRegistries.BLOCK, Registries.BLOCK);
            loadTags(packs, BuiltInRegistries.FLUID, Registries.FLUID);
            var lookup = VanillaRegistries.createWorldLookup();
            var access = new RegistryAccess.ImmutableRegistryAccess(List.of(
                    BuiltInRegistries.BLOCK, BuiltInRegistries.FLUID,
                    copyRegistry(lookup, Registries.STRUCTURE), copyRegistry(lookup, Registries.PLACED_FEATURE)));
            oracleRegistries = access;
            var stem = WorldPresets.createNormalWorldDimensions(lookup).get(dimension).orElseThrow();
            var generator = (NoiseBasedChunkGenerator) stem.generator();
            var settings = generator.generatorSettings().value();
            // HeightRangePredicate obtains the generator through
            // WorldGenLevel.getLevel().getChunkSource().getGenerator(). This
            // minimal chain supports only that query; it does not start a server.
            var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
            unsafeField.setAccessible(true);
            var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
            var level = (OracleLevel) unsafe.allocateInstance(OracleLevel.class);
            level.registries = access;
            var chunkSource = (ServerChunkCache) unsafe.allocateInstance(ServerChunkCache.class);
            var chunkMap = (ChunkMap) unsafe.allocateInstance(ChunkMap.class);
            setField(chunkMap, "worldGenContext", new WorldGenContext(level, generator, null, null, null, null));
            setField(chunkSource, "chunkMap", chunkMap);
            setField(level, "chunkSource", chunkSource);
            var random = RandomState.create(lookup.lookupOrThrow(Registries.NOISE), seed, settings);
            var resolver = generator.getBiomeSource().createUncachedResolver(random);
            var plains = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
            var ids = new IdMapper<Holder<Biome>>();
            lookup.lookupOrThrow(Registries.BIOME).listElements().forEach(ids::add);
            var factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
                    Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), plains, null);
            var dim = stem.type().value();
            var height = LevelHeightAccessor.create(dim.minY(), dim.height());
            var ns = settings.noiseSettings().clampToHeightAccessor(height);
            var picker = (Aquifer.FluidPicker) (x, y, z) -> y < Math.min(-54, settings.seaLevel())
                    ? new Aquifer.FluidStatus(-54, Blocks.LAVA.defaultBlockState())
                    : new Aquifer.FluidStatus(settings.seaLevel(), settings.defaultFluid());
            var biomeChunks = new HashMap<ChunkPos, ProtoChunk>();
            for (var pos : biomeOrder) {
                var c = new ProtoChunk(pos, UpgradeData.EMPTY, height, factory, null);
                c.fillBiomesFromNoise(resolver);
                c.setPersistedStatus(ChunkStatus.BIOMES);
                biomeChunks.put(pos, c);
            }
            // Both surface generation and FEATURES use WorldGenRegion's
            // stored biome palettes. The resolver's tie-breaking is stateful.
            var biomeManager = new BiomeManager((x, y, z) -> {
                var pos = new ChunkPos(Math.floorDiv(x, 4), Math.floorDiv(z, 4));
                var c = biomeChunks.get(pos);
                if (c == null) throw new AssertionError("missing biome chunk " + pos);
                return c.getNoiseBiome(x, y, z);
            }, BiomeManager.obfuscateSeed(seed));
            var chunks = new HashMap<ChunkPos, ProtoChunk>();
            for (int dz = -radius; dz <= radius; dz++) for (int dx = -radius; dx <= radius; dx++) {
                var pos = new ChunkPos(cx + dx, cz + dz);
                var c = Objects.requireNonNull(biomeChunks.get(pos));
                chunks.put(pos, c);
                var volume = new DensityVolume(16, ns.height(), 16, pos.x() * 16, ns.minY(), pos.z() * 16);
                try (var noise = new NoiseChunk(random, null, settings, picker, Blender.empty(), volume)) {
                    method("doFill").invoke(generator, noise, c);
                    method("buildSurface").invoke(generator, c, noise, random, biomeManager,
                            generator.getBiomeSource().possibleBiomes(), settings.materialRule().value());
                    method("generateCarvers").invoke(generator, c, Blender.empty(), noise, random,
                            biomeManager, null, settings.materialRule().value());
                }
                c.setPersistedStatus(ChunkStatus.TERRAIN);
            }
            // Match WorldGenRegion's positional RNG and per-region tick counter.
            var active = new ChunkPos[] { center };
            var regionRandom = new net.minecraft.util.RandomSource[] { null };
            var subTicks = new java.util.concurrent.atomic.AtomicLong();
            var blockTicks = new WorldGenTickAccess<Block>(pos -> Objects.requireNonNull(chunks.get(chunk(pos))).getBlockTicks());
            var fluidTicks = new WorldGenTickAccess<Fluid>(pos -> Objects.requireNonNull(chunks.get(chunk(pos))).getFluidTicks());
            var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                    new Class<?>[]{WorldGenLevel.class}, (p, m, a) -> {
                switch (m.getName()) {
                    case "getSeed": return seed;
                    case "getLevel": return level;
                    case "getSeaLevel": return settings.seaLevel();
                    case "getRandom": return regionRandom[0];
                    case "getGameTime": return 0L;
                    case "nextSubTickCount": return subTicks.getAndIncrement();
                    case "getBlockTicks": return blockTicks;
                    case "getFluidTicks": return fluidTicks;
                    case "registryAccess": return access;
                    case "getMinY": return dim.minY();
                    case "getHeight":
                        if (a == null || a.length == 0) return dim.height();
                        int x = (int) a[1], z = (int) a[2];
                        var ch = chunks.get(new ChunkPos(Math.floorDiv(x, 16), Math.floorDiv(z, 16)));
                        if (ch == null) throw new AssertionError("missing height chunk " + x + "," + z);
                        return ch.getHeight((Heightmap.Types) a[0], x & 15, z & 15) + 1;
                    case "getChunk":
                        ChunkPos cp;
                        if (a[0] instanceof BlockPos b) cp = chunk(b);
                        else cp = new ChunkPos((int) a[0], (int) a[1]);
                        var found = chunks.get(cp);
                        if (found == null) throw new AssertionError("missing chunk " + cp);
                        return found;
                    case "getBiome": return biomeManager.getBiome((BlockPos) a[0]);
                    case "getRawBrightness":
                        // This comparison uses an uninitialized, undrained
                        // Nether light engine, matching the Rust batch's
                        // fresh no-skylight snapshot. Other light states
                        // require a real light-engine oracle.
                        if (!dimension.equals(LevelStem.NETHER) || ((int) a[1]) != 0)
                            throw new UnsupportedOperationException("uncaptured raw brightness");
                        return 0;
                    case "isStateAtPosition":
                    case "isFluidAtPosition":
                        var atTest = (BlockPos) a[0];
                        var testChunk = chunks.get(chunk(atTest));
                        if (testChunk == null) throw new AssertionError("missing predicate chunk " + atTest);
                        var predicate = (java.util.function.Predicate<Object>) a[1];
                        return predicate.test(m.getName().equals("isStateAtPosition")
                                ? testChunk.getBlockState(atTest) : testChunk.getFluidState(atTest));
                    case "getBlockState":
                    case "getFluidState":
                        var at = (BlockPos) a[0];
                        var source = chunks.get(chunk(at));
                        if (source == null) throw new AssertionError("missing block chunk " + at);
                        return m.getName().equals("getBlockState") ? source.getBlockState(at) : source.getFluidState(at);
                    case "getBlockEntity":
                        var entityPos = (BlockPos) a[0];
                        var entityChunk = Objects.requireNonNull(chunks.get(chunk(entityPos)));
                        var entity = entityChunk.getBlockEntity(entityPos);
                        if (entity != null) return entity;
                        var pending = entityChunk.getBlockEntityNbt(entityPos);
                        var entityState = entityChunk.getBlockState(entityPos);
                        if (pending == null) return null;
                        if (!pending.getStringOr("id", "").equals("DUMMY") || !entityState.is(Blocks.END_GATEWAY))
                            throw new UnsupportedOperationException("unsupported block entity " + entityPos);
                        var created = ((EntityBlock) entityState.getBlock()).newBlockEntity(entityPos, entityState);
                        if (created == null) throw new AssertionError("gateway block entity missing");
                        entityChunk.setBlockEntity(created);
                        return created;
                    case "ensureCanWrite":
                        var q = (BlockPos) a[0];
                        var qp = chunk(q);
                        return Math.abs(qp.x() - active[0].x()) <= 1 && Math.abs(qp.z() - active[0].z()) <= 1
                                && q.getY() >= dim.minY() && q.getY() < dim.minY() + dim.height();
                    case "setBlock":
                        var pos = (BlockPos) a[0];
                        var target = chunks.get(chunk(pos));
                        var targetPos = chunk(pos);
                        if (target == null || Math.abs(targetPos.x() - active[0].x()) > 1
                                || Math.abs(targetPos.z() - active[0].z()) > 1
                                || pos.getY() < dim.minY() || pos.getY() >= dim.minY() + dim.height()) return false;
                        var state = (BlockState) a[1];
                        int flags = (int) a[2];
                        if (state.hasBlockEntity() && !state.is(Blocks.END_GATEWAY))
                            throw new UnsupportedOperationException("block entity write " + pos);
                        var previous = target.setBlockState(pos, state, flags);
                        if (state.is(Blocks.END_GATEWAY)) {
                            var dummy = new net.minecraft.nbt.CompoundTag();
                            dummy.putString("id", "DUMMY");
                            dummy.putInt("x", pos.getX()); dummy.putInt("y", pos.getY()); dummy.putInt("z", pos.getZ());
                            target.setBlockEntityNbt(dummy);
                        } else if (previous != null && previous.hasBlockEntity()) {
                            if (!previous.is(Blocks.END_GATEWAY))
                                throw new UnsupportedOperationException("block entity removal " + pos);
                            target.removeBlockEntity(pos);
                        }
                        if ((flags & 16) == 0) {
                            var post = state.getPostProcessPos((BlockGetter) p, pos);
                            if (post != null) Objects.requireNonNull(chunks.get(chunk(post))).markPosForPostProcessing(post);
                        }
                        return true;
                    case "setCurrentlyGenerating": return null;
                    case "addFreshEntity":
                        if (!(a[0] instanceof EndCrystal crystal))
                            throw new UnsupportedOperationException("unsupported generated entity " + a[0]);
                        var destination = chunks.get(chunk(crystal.blockPosition()));
                        if (destination == null) throw new AssertionError("missing crystal chunk");
                        destination.addEntity(crystal);
                        return true;
                    case "isClientSide": return false;
                    default:
                        if (m.isDefault() && supportedDefaults.contains(m.getName()))
                            return InvocationHandler.invokeDefault(p, m, a);
                        throw new UnsupportedOperationException(m.toString());
                }
            });
            var structures = new StructureManager(world, new WorldOptions(seed, false, false), null);
            output.println("RESULT_BEGIN");
            dump("before", chunks, dim.minY(), dim.height());
            for (var featurePos : order) {
                active[0] = featurePos;
                regionRandom[0] = random.getOrCreateRandomFactory(Identifier.withDefaultNamespace("worldgen_region_random"))
                        .at(featurePos.getWorldPosition());
                subTicks.set(0);
                generator.applyBiomeDecoration(world, chunks.get(featurePos), structures);
                chunks.get(featurePos).setPersistedStatus(ChunkStatus.FEATURES);
            }
            dump("after", chunks, dim.minY(), dim.height());
            output.println("RESULT_END");
        }
    }
}
