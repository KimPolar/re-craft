import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;

public class HugeFungusStatesOracle {
    public static void main(String[] args) {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (String name : List.of(
            "air", "cave_air", "void_air", "water", "lava", "stone", "bedrock", "netherrack",
            "basalt", "blackstone", "soul_sand", "soul_soil", "gravel", "magma_block",
            "ancient_debris", "nether_quartz_ore", "nether_gold_ore", "glowstone",
            "crimson_nylium", "warped_nylium", "crimson_stem", "warped_stem",
            "nether_wart_block", "warped_wart_block", "shroomlight", "crimson_fungus",
            "warped_fungus", "crimson_roots", "warped_roots", "nether_sprouts",
            "weeping_vines", "weeping_vines_plant", "twisting_vines", "twisting_vines_plant")) {
            var id = Identifier.parse("minecraft:" + name);
            if (!BuiltInRegistries.BLOCK.containsKey(id)) throw new AssertionError(id);
            for (var state : BuiltInRegistries.BLOCK.getValue(id).getStateDefinition().getPossibleStates()) {
                var properties = new TreeMap<String,String>();
                state.getValues().forEach(value -> properties.put(value.property().getName(), value.valueName()));
                var key = new StringBuilder(id.toString()).append('|');
                properties.forEach((property,value) -> key.append(property).append('=').append(value).append(';'));
                System.out.printf("S %s %s %s %s %s%n", key, state.canBeReplaced(), state.hasBlockEntity(),
                    PoiTypes.hasPoi(state), state.getPostProcessPos(null, BlockPos.ZERO) != null);
            }
        }
    }
}
