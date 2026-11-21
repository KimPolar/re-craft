import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BiomeTags;
import net.minecraft.util.*;
import net.minecraft.world.Difficulty;
import net.minecraft.world.DifficultyInstance;
import net.minecraft.world.entity.*;
import net.minecraft.world.entity.animal.chicken.Chicken;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.storage.TagValueOutput;
import sun.misc.Unsafe;

// Compare the actual 26.3 animal initialization and RNG across local
// difficulty values. Worldgen attributes are checked separately by
// WorldgenStaticEnvironmentOracle.
public class WorldgenAnimalClockOracle {
    static Unsafe unsafe;
    static HolderLookup.Provider lookup;
    static RegistryAccess access;
    static GeneratedFarmAnimalOracle.World farmWorld;
    static GeneratedHorseOracle.World horseWorld;
    static GeneratedSheepOracle.World sheepWorld;
    static GeneratedTurtleOracle.World turtleWorld;
    static java.lang.reflect.Field eggTime;
    static java.lang.reflect.Method bindTags;

    record Outcome(List<CompoundTag> entities, long nextRandom) {}

    static Outcome run(String species, String biomeName, boolean legacy, long seed,
                       DifficultyInstance difficulty) throws Exception {
        RandomSource root = legacy ? new LegacyRandomSource(seed) : new XoroshiroRandomSource(seed);
        var random = root.forkPositional().fromHashOf(Identifier.withDefaultNamespace("worldgen_region_random"))
            .forkPositional().at(-13 << 4, 0, 17 << 4);
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(
            ResourceKey.create(Registries.BIOME, Identifier.parse(biomeName)));
        var tags = new ArrayList<net.minecraft.tags.TagKey<Biome>>();
        if (biomeName.equals("minecraft:desert")) tags.add(BiomeTags.SPAWNS_WARM_VARIANT_FARM_ANIMALS);
        if (biomeName.equals("minecraft:snowy_plains")) tags.add(BiomeTags.SPAWNS_COLD_VARIANT_FARM_ANIMALS);
        bindTags.invoke(biome, tags);
        var region = (ServerLevelAccessor) Proxy.newProxyInstance(
            ServerLevelAccessor.class.getClassLoader(), new Class<?>[] { ServerLevelAccessor.class },
            (proxy, method, arguments) -> switch (method.getName()) {
                case "getRandom" -> random;
                case "getBiome" -> biome;
                case "registryAccess" -> access;
                case "environmentAttributes" -> null;
                default -> throw new AssertionError(method);
            });
        SpawnGroupData group = null;
        var records = new ArrayList<CompoundTag>();
        for (int index = 0; index < 6; index++) {
            Mob animal = switch (species) {
                case "sheep" -> new GeneratedSheepOracle.TestSheep(sheepWorld);
                case "horse" -> new GeneratedHorseOracle.TestHorse(horseWorld);
                case "donkey" -> new GeneratedHorseOracle.TestDonkey(horseWorld);
                case "pig" -> new GeneratedFarmAnimalOracle.TestPig(farmWorld);
                case "cow" -> new GeneratedFarmAnimalOracle.TestCow(farmWorld);
                case "chicken" -> new GeneratedFarmAnimalOracle.TestChicken(farmWorld);
                case "turtle" -> new GeneratedTurtleOracle.TestTurtle(turtleWorld);
                default -> throw new AssertionError(species);
            };
            if (animal instanceof Chicken chicken) eggTime.setInt(chicken, 6000 + index);
            animal.setUUID(new UUID(1, 2));
            animal.setPos(3.5, 64, -2.5);
            animal.setYRot(22.5f);
            animal.setXRot(0);
            group = animal.finalizeSpawn(region, difficulty, EntitySpawnReason.CHUNK_GENERATION, group);
            var output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, lookup);
            if (!animal.save(output)) throw new AssertionError("entity not saved: " + species);
            var tag = output.buildResult();
            tag.getList("attributes").ifPresent(attributes -> attributes.sort(
                Comparator.comparing(value -> ((CompoundTag) value).getString("id").orElseThrow())));
            records.add(tag);
        }
        return new Outcome(records, random.nextLong());
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        lookup = VanillaRegistries.createWorldLookup();
        access = new RegistryAccess.ImmutableRegistryAccess(List.of(
            GeneratedFarmAnimalOracle.registry(Registries.PIG_VARIANT, lookup.lookupOrThrow(Registries.PIG_VARIANT).listElements().toList()),
            GeneratedFarmAnimalOracle.registry(Registries.COW_VARIANT, lookup.lookupOrThrow(Registries.COW_VARIANT).listElements().toList()),
            GeneratedFarmAnimalOracle.registry(Registries.CHICKEN_VARIANT, lookup.lookupOrThrow(Registries.CHICKEN_VARIANT).listElements().toList()),
            GeneratedFarmAnimalOracle.registry(Registries.PIG_SOUND_VARIANT, lookup.lookupOrThrow(Registries.PIG_SOUND_VARIANT).listElements().toList()),
            GeneratedFarmAnimalOracle.registry(Registries.COW_SOUND_VARIANT, lookup.lookupOrThrow(Registries.COW_SOUND_VARIANT).listElements().toList()),
            GeneratedFarmAnimalOracle.registry(Registries.CHICKEN_SOUND_VARIANT, lookup.lookupOrThrow(Registries.CHICKEN_SOUND_VARIANT).listElements().toList())
        ));
        var unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (Unsafe) unsafeField.get(null);
        GeneratedFarmAnimalOracle.unsafe = unsafe;
        GeneratedFarmAnimalOracle.access = access;
        GeneratedHorseOracle.unsafe = unsafe;
        GeneratedHorseOracle.access = access;
        farmWorld = (GeneratedFarmAnimalOracle.World) unsafe.allocateInstance(GeneratedFarmAnimalOracle.World.class);
        horseWorld = (GeneratedHorseOracle.World) unsafe.allocateInstance(GeneratedHorseOracle.World.class);
        sheepWorld = (GeneratedSheepOracle.World) unsafe.allocateInstance(GeneratedSheepOracle.World.class);
        turtleWorld = (GeneratedTurtleOracle.World) unsafe.allocateInstance(GeneratedTurtleOracle.World.class);
        eggTime = Chicken.class.getDeclaredField("eggTime");
        eggTime.setAccessible(true);
        bindTags = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bindTags.setAccessible(true);

        var difficulties = List.of(
            new DifficultyInstance(Difficulty.PEACEFUL, 0L, 0L, 0.0f),
            new DifficultyInstance(Difficulty.EASY, 0L, 0L, 0.0f),
            new DifficultyInstance(Difficulty.NORMAL, 72000L, 3600000L, 0.5f),
            new DifficultyInstance(Difficulty.HARD, 10000000L, 3600000L, 1.0f));
        int cases = 0;
        for (var species : List.of("sheep", "horse", "donkey", "pig", "cow", "chicken", "turtle")) {
            for (var biome : List.of("minecraft:plains", "minecraft:desert", "minecraft:snowy_plains")) {
                for (boolean legacy : new boolean[] { true, false }) {
                    for (long seed : new long[] { 0L, 42L, -1L, Long.MAX_VALUE }) {
                        var baseline = run(species, biome, legacy, seed, null);
                        for (var difficulty : difficulties) {
                            var actual = run(species, biome, legacy, seed, difficulty);
                            if (!baseline.equals(actual)) throw new AssertionError(
                                "difficulty affected " + species + " " + biome + " " + legacy + " " + seed);
                            cases++;
                        }
                    }
                }
            }
        }
        System.out.println("checked=" + cases);
    }
}
