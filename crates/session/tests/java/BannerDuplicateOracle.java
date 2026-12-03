import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.component.DataComponentPatch;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.network.chat.Component;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.item.DyeColor;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.ItemStackTemplate;
import net.minecraft.world.item.component.CustomData;
import net.minecraft.world.item.crafting.BannerDuplicateRecipe;
import net.minecraft.world.item.crafting.CraftingInput;
import net.minecraft.world.item.crafting.Ingredient;
import net.minecraft.world.level.block.entity.BannerPatternLayers;
import net.minecraft.world.level.block.entity.BannerPatterns;

/** Direct 26.3 recipe and remainder comparisons with controlled inputs. */
public final class BannerDuplicateOracle {
    private static final String[] COLORS = {"white", "orange", "magenta", "light_blue",
        "yellow", "lime", "pink", "gray", "light_gray", "cyan", "purple", "blue",
        "brown", "green", "red", "black"};

    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var reloadable = VanillaRegistries.createReloadableLookup(lookup);
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(reloadable)) pending.apply();
        var registry = lookup.lookupOrThrow(Registries.BANNER_PATTERN);
        var pattern = registry.getOrThrow(BannerPatterns.STRIPE_BOTTOM);
        out.println("BEGIN_RESULT");
        for (String color : COLORS) {
            Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:" + color + "_banner"));
            var recipe = new BannerDuplicateRecipe(Ingredient.of(item), new ItemStackTemplate(item));
            for (int width : new int[]{2, 3}) {
                for (int first = 0; first <= 7; first++) {
                    for (int second = 0; second <= 7; second++) {
                        for (int count : new int[]{1, 4}) {
                            var stacks = new ArrayList<ItemStack>();
                            for (int index = 0; index < width * width; index++) stacks.add(ItemStack.EMPTY);
                            stacks.set(0, banner(item, first, count, pattern));
                            stacks.set(stacks.size() - 1, banner(item, second, count, pattern));
                            var input = CraftingInput.of(width, width, stacks);
                            boolean matches = recipe.matches(input, null);
                            var result = matches ? recipe.assemble(input) : ItemStack.EMPTY;
                            int source = first > 0 && first <= 6 ? 0 : input.size() - 1;
                            boolean copied = matches && ItemStack.isSameItemSameComponents(result, input.getItem(source));
                            var remainder = recipe.getRemainingItems(input);
                            out.printf("B %s %d %d %d %d %s %d %s %d %d%n",
                                    color, width, first, second, count, matches, result.getCount(), copied,
                                    remainder.get(0).getCount(), remainder.get(input.size() - 1).getCount());
                        }
                    }
                }
            }
            Item other = BuiltInRegistries.ITEM.getValue(Identifier.parse(
                    color.equals("black") ? "minecraft:white_banner" : "minecraft:black_banner"));
            var mismatch = CraftingInput.of(2, 1, List.of(banner(item, 1, 1, pattern), new ItemStack(other)));
            out.printf("M %s %s%n", color, recipe.matches(mismatch, null));
        }
        Item white = BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:white_banner"));
        Item red = BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:red_banner"));
        var source = banner(white, 1, 4, pattern);
        var input = CraftingInput.of(2, 1, List.of(source, new ItemStack(white, 4)));
        for (int mode = 0; mode < 4; mode++) {
            var patch = DataComponentPatch.builder();
            if (mode == 1) {
                patch.set(DataComponents.CUSTOM_NAME, Component.literal("Template"));
                patch.set(DataComponents.MAX_STACK_SIZE, 2);
            } else if (mode == 2) {
                var layer = new BannerPatternLayers.Layer(registry.getOrThrow(BannerPatterns.CROSS), DyeColor.BLUE);
                patch.set(DataComponents.BANNER_PATTERNS, new BannerPatternLayers(List.of(layer, layer)));
            } else if (mode == 3) {
                patch.remove(DataComponents.BANNER_PATTERNS);
                patch.remove(DataComponents.CUSTOM_NAME);
            }
            var template = new ItemStackTemplate(red, patch.build()).withCount(2);
            var recipe = new BannerDuplicateRecipe(Ingredient.of(white), template);
            if (!recipe.matches(input, null)) throw new AssertionError("template recipe did not match");
            var result = recipe.assemble(input);
            var name = result.get(DataComponents.CUSTOM_NAME);
            int layers = result.getOrDefault(DataComponents.BANNER_PATTERNS, BannerPatternLayers.EMPTY).layers().size();
            out.printf("T %d %s %d %d %s %s %d %s%n", mode,
                    BuiltInRegistries.ITEM.getKey(result.getItem()), result.getCount(), result.getMaxStackSize(),
                    result.has(DataComponents.BANNER_PATTERNS), name == null ? "-" : name.getString().replace(' ', '_'),
                    layers, result.has(DataComponents.CUSTOM_DATA));
        }
        out.println("END_RESULT");
    }

    private static ItemStack banner(Item item, int countLayers, int count,
            net.minecraft.core.Holder<net.minecraft.world.level.block.entity.BannerPattern> pattern) {
        var stack = new ItemStack(item, count);
        if (countLayers > 0) {
            var layers = new ArrayList<BannerPatternLayers.Layer>();
            for (int index = 0; index < countLayers; index++) {
                layers.add(new BannerPatternLayers.Layer(pattern, index % 2 == 0 ? DyeColor.RED : DyeColor.BLUE));
            }
            stack.set(DataComponents.BANNER_PATTERNS, new BannerPatternLayers(layers));
            stack.set(DataComponents.CUSTOM_NAME, Component.literal("Patterned banner"));
            var data = new CompoundTag();
            data.putInt("example", 42);
            stack.set(DataComponents.CUSTOM_DATA, CustomData.of(data));
        }
        return stack;
    }
}
