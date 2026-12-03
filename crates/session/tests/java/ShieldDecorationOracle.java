import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.component.DataComponents;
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
import net.minecraft.world.item.crafting.CraftingInput;
import net.minecraft.world.item.crafting.Ingredient;
import net.minecraft.world.item.crafting.ShieldDecorationRecipe;
import net.minecraft.world.level.block.entity.BannerPatternLayers;
import net.minecraft.world.level.block.entity.BannerPatterns;

/** Compare shield decoration, preserved components, and consumed ingredients. */
public final class ShieldDecorationOracle {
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
        var pattern = lookup.lookupOrThrow(Registries.BANNER_PATTERN).getOrThrow(BannerPatterns.STRIPE_BOTTOM);
        Item shield = BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:shield"));
        out.println("BEGIN_RESULT");
        for (String color : COLORS) {
            Item banner = BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:" + color + "_banner"));
            var recipe = new ShieldDecorationRecipe(Ingredient.of(banner), Ingredient.of(shield), new ItemStackTemplate(shield));
            for (int width : new int[]{2, 3}) for (int layers : new int[]{0, 1, 3, 7})
                for (int targetLayers : new int[]{0, 1}) for (boolean colored : new boolean[]{false, true})
                    for (boolean reversed : new boolean[]{false, true}) {
                        var bannerStack = new ItemStack(banner, 4);
                        if (layers > 0) bannerStack.set(DataComponents.BANNER_PATTERNS, layers(layers, pattern));
                        bannerStack.set(DataComponents.CUSTOM_NAME, Component.literal("Banner name"));
                        var shieldStack = new ItemStack(shield);
                        shieldStack.set(DataComponents.DAMAGE, 11);
                        shieldStack.set(DataComponents.CUSTOM_NAME, Component.literal("Shield name"));
                        var data = new CompoundTag();
                        data.putInt("example", 42);
                        shieldStack.set(DataComponents.CUSTOM_DATA, CustomData.of(data));
                        if (targetLayers > 0) shieldStack.set(DataComponents.BANNER_PATTERNS, layers(targetLayers, pattern));
                        if (colored) shieldStack.set(DataComponents.BASE_COLOR, DyeColor.BLUE);
                        var stacks = new ArrayList<ItemStack>();
                        for (int index = 0; index < width * width; index++) stacks.add(ItemStack.EMPTY);
                        int bannerSlot = reversed ? stacks.size() - 1 : 0;
                        int shieldSlot = reversed ? 0 : stacks.size() - 1;
                        stacks.set(bannerSlot, bannerStack);
                        stacks.set(shieldSlot, shieldStack);
                        var input = CraftingInput.of(width, width, stacks);
                        boolean matches = recipe.matches(input, null);
                        var result = matches ? recipe.assemble(input) : ItemStack.EMPTY;
                        var base = result.get(DataComponents.BASE_COLOR);
                        var name = result.get(DataComponents.CUSTOM_NAME);
                        var remaining = recipe.getRemainingItems(input);
                        out.printf("S %s %d %d %d %s %s %s %s %d %d %s %s %d %d%n",
                            color, width, layers, targetLayers, colored, reversed, matches,
                            base == null ? "-" : base.getSerializedName(),
                            result.getOrDefault(DataComponents.BANNER_PATTERNS, BannerPatternLayers.EMPTY).layers().size(),
                            result.getOrDefault(DataComponents.DAMAGE, 0),
                            name == null ? "-" : name.getString().replace(' ', '_'),
                            result.has(DataComponents.CUSTOM_DATA), remaining.get(bannerSlot).getCount(), remaining.get(shieldSlot).getCount());
                    }
        }
        out.println("END_RESULT");
    }

    private static BannerPatternLayers layers(int count,
            net.minecraft.core.Holder<net.minecraft.world.level.block.entity.BannerPattern> pattern) {
        var layers = new ArrayList<BannerPatternLayers.Layer>();
        for (int index = 0; index < count; index++) {
            layers.add(new BannerPatternLayers.Layer(pattern, index % 2 == 0 ? DyeColor.RED : DyeColor.BLUE));
        }
        return new BannerPatternLayers(List.copyOf(layers));
    }
}
