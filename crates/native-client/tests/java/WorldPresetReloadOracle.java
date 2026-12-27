import com.mojang.serialization.Lifecycle;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.client.gui.components.CycleButton;
import net.minecraft.client.gui.screens.worldselection.WorldCreationContext;
import net.minecraft.client.gui.screens.worldselection.WorldCreationUiState;
import net.minecraft.client.gui.screens.worldselection.WorldCreationUiState.SelectedGameMode;
import net.minecraft.client.gui.screens.worldselection.WorldCreationUiState.WorldTypeEntry;
import net.minecraft.core.Holder;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.RegistrationInfo;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.network.chat.Component;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.tags.WorldPresetTags;
import net.minecraft.world.level.levelgen.WorldDimensions;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.presets.WorldPreset;
import net.minecraft.world.level.levelgen.presets.WorldPresets;

// Exercises the actual 26.3 UI state and CycleButton without opening a window.
public class WorldPresetReloadOracle {
    private static final String NORMAL = "minecraft:normal";
    private static final String FLAT = "minecraft:flat";
    private static final String CUSTOM = "example:custom";
    private static final String DEBUG = "minecraft:debug_all_block_states";

    private static ResourceKey<WorldPreset> key(String name) {
        return ResourceKey.create(Registries.WORLD_PRESET, Identifier.parse(name));
    }

    private static Registry<WorldPreset> registry(
            WorldDimensions dimensions, List<String> names, List<String> normal, List<String> alt) {
        var registry = new MappedRegistry<WorldPreset>(Registries.WORLD_PRESET, Lifecycle.stable());
        for (var name : names) {
            registry.register(key(name), new WorldPreset(dimensions.dimensions()), RegistrationInfo.BUILT_IN);
        }
        var normalHolders = new ArrayList<Holder<WorldPreset>>();
        var altHolders = new ArrayList<Holder<WorldPreset>>();
        for (var name : normal) normalHolders.add(registry.get(key(name)).orElseThrow());
        for (var name : alt) altHolders.add(registry.get(key(name)).orElseThrow());
        registry.bindTags(Map.of(WorldPresetTags.NORMAL, normalHolders, WorldPresetTags.EXTENDED, altHolders));
        return registry.freeze();
    }

    private static WorldCreationContext context(Registry<WorldPreset> registry, WorldDimensions dimensions) {
        var access = new RegistryAccess.ImmutableRegistryAccess(List.of(registry)).freeze();
        var layers = new LayeredRegistryAccess<RegistryLayer>(List.of(RegistryLayer.WORLD))
                .replaceFrom(RegistryLayer.WORLD, access);
        return new WorldCreationContext(new WorldOptions(42, true, false), null, dimensions, layers, null, null, null);
    }

    private static void field(Object target, String name, Object value) throws Exception {
        Field field = target.getClass().getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    private static String selected(WorldCreationUiState state) {
        return state.getWorldType().preset().unwrapKey().orElseThrow().identifier().toString();
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var dimensions = WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup());
        var old = registry(dimensions, List.of(NORMAL, FLAT, CUSTOM, DEBUG),
                List.of(NORMAL, FLAT, CUSTOM), List.of(NORMAL, FLAT, CUSTOM, DEBUG));
        var names = List.of(
                List.of(NORMAL, FLAT, DEBUG),
                List.of(NORMAL, FLAT, CUSTOM, DEBUG),
                List.of(NORMAL, FLAT, CUSTOM, DEBUG),
                List.of(NORMAL, FLAT, DEBUG),
                List.of(NORMAL, FLAT, CUSTOM, DEBUG));
        var normalLists = List.of(
                List.of(NORMAL, FLAT), List.of(FLAT, NORMAL), List.of(CUSTOM, FLAT, NORMAL),
                List.of(FLAT, NORMAL), List.of(NORMAL, FLAT));
        var altLists = List.of(
                List.of(NORMAL, FLAT, DEBUG), List.of(FLAT, NORMAL, DEBUG),
                List.of(CUSTOM, FLAT, NORMAL, DEBUG), List.of(NORMAL, FLAT, DEBUG),
                List.of(NORMAL, CUSTOM, FLAT, DEBUG));
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        Method cycle = CycleButton.class.getDeclaredMethod("cycleValue", int.class);
        cycle.setAccessible(true);
        Field index = CycleButton.class.getDeclaredField("index");
        index.setAccessible(true);
        try (var out = Files.newBufferedWriter(Path.of(args[0]))) {
            for (int scenario = 0; scenario < names.size(); scenario++) {
                for (boolean useAlt : new boolean[] {false, true}) {
                    var state = (WorldCreationUiState) unsafe.allocateInstance(WorldCreationUiState.class);
                    field(state, "listeners", new ArrayList<>());
                    field(state, "normalPresetList", new ArrayList<>());
                    field(state, "altPresetList", new ArrayList<>());
                    field(state, "gameMode", SelectedGameMode.SURVIVAL);
                    field(state, "generateStructures", true);
                    field(state, "worldType", new WorldTypeEntry(old.get(key(CUSTOM)).orElseThrow()));
                    state.setSettings(context(old, dimensions));
                    final boolean[] alt = {false};
                    var values = new CycleButton.ValueListSupplier<WorldTypeEntry>() {
                        public List<WorldTypeEntry> getSelectedList() {
                            return alt[0] ? state.getAltPresetList() : state.getNormalPresetList();
                        }
                        public List<WorldTypeEntry> getDefaultList() { return state.getNormalPresetList(); }
                    };
                    var button = CycleButton.<WorldTypeEntry>builder(value -> Component.literal("type"), state.getWorldType())
                            .withValues(values)
                            .create(0, 0, 150, 20, Component.literal("type"), (b, value) -> state.setWorldType(value));
                    state.addListener(changed -> button.setValue(changed.getWorldType()));
                    button.setValue(state.getWorldType());
                    alt[0] = useAlt;
                    var updated = registry(dimensions, names.get(scenario), normalLists.get(scenario), altLists.get(scenario));
                    state.setSettings(context(updated, dimensions));
                    for (int step = 0; step < 3; step++) {
                        if (step != 0) cycle.invoke(button, step == 1 ? 1 : -1);
                        out.write(scenario + " " + useAlt + " " + step + " " + selected(state) + " " + index.getInt(button) + "\n");
                    }
                }
            }
            var fallbackIds = List.of("z:a", "a:b", "a:a", "z:a-foo", "a:a/child", "a:a_foo", "a:a.foo", "a:a-foo")
                    .stream().map(Identifier::parse)
                    .sorted(java.util.Comparator.comparing(id -> Identifier.fromNamespaceAndPath(
                            id.getNamespace(), "worldgen/world_preset/" + id.getPath() + ".json")))
                    .map(Identifier::toString).toList();
            var fallbackRegistry = registry(dimensions, fallbackIds, List.of(), List.of());
            var fallbackState = (WorldCreationUiState) unsafe.allocateInstance(WorldCreationUiState.class);
            field(fallbackState, "listeners", new ArrayList<>());
            field(fallbackState, "normalPresetList", new ArrayList<>());
            field(fallbackState, "altPresetList", new ArrayList<>());
            field(fallbackState, "gameMode", SelectedGameMode.SURVIVAL);
            field(fallbackState, "generateStructures", true);
            field(fallbackState, "worldType", new WorldTypeEntry(old.get(key(CUSTOM)).orElseThrow()));
            fallbackState.setSettings(context(fallbackRegistry, dimensions));
            var normal = fallbackState.getNormalPresetList().stream()
                    .map(entry -> entry.preset().unwrapKey().orElseThrow().identifier().toString()).toList();
            var alternate = fallbackState.getAltPresetList().stream()
                    .map(entry -> entry.preset().unwrapKey().orElseThrow().identifier().toString()).toList();
            out.write("FALLBACK " + selected(fallbackState) + " " + String.join(",", normal)
                    + " " + String.join(",", alternate) + "\n");
        }
    }
}
