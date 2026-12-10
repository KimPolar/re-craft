import java.lang.reflect.Proxy;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.FluidTags;
import net.minecraft.world.level.LevelReader;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeGenerationSettings;
import net.minecraft.world.level.biome.BiomeSpecialEffects;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.material.Fluids;

public class PrecipitationWaterOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var biome = new Biome.BiomeBuilder()
            .temperature(0.0f).downfall(0.5f).hasPrecipitation(true)
            .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
            .generationSettings(BiomeGenerationSettings.EMPTY).build();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        var center = new BlockPos(8, 0, 8);
        var directions = new Direction[] {Direction.WEST, Direction.EAST, Direction.NORTH, Direction.SOUTH};
        var levels = new int[] {0, 1, 8};
        Map<BlockPos, BlockState> blocks = new HashMap<>();
        blocks.put(center, Blocks.WATER.defaultBlockState());
        var world = (LevelReader) Proxy.newProxyInstance(
            LevelReader.class.getClassLoader(), new Class<?>[] {LevelReader.class},
            (proxy, method, arguments) -> switch (method.getName()) {
                case "getSeaLevel" -> 63;
                case "isInsideBuildHeight" -> (int) arguments[0] >= 0 && (int) arguments[0] < 32;
                case "getBrightness" -> 0;
                case "getBlockState" -> blocks.getOrDefault(arguments[0], Blocks.AIR.defaultBlockState());
                case "getFluidState" -> blocks.getOrDefault(arguments[0], Blocks.AIR.defaultBlockState()).getFluidState();
                case "isWaterAt" -> blocks.getOrDefault(arguments[0], Blocks.AIR.defaultBlockState())
                    .getFluidState().is(FluidTags.WATER);
                default -> throw new UnsupportedOperationException(method.toString());
            });
        System.out.println("BEGIN_RESULT");
        for (int mask = 0; mask < 4; mask++) {
            bind.invoke(Fluids.WATER.builtInRegistryHolder(), (mask & 1) != 0 ? List.of(FluidTags.WATER) : List.of());
            bind.invoke(Fluids.FLOWING_WATER.builtInRegistryHolder(), (mask & 2) != 0 ? List.of(FluidTags.WATER) : List.of());
            for (int combination = 0; combination < 81; combination++) {
                int value = combination;
                for (var direction : directions) {
                    int level = levels[value % levels.length];
                    value /= levels.length;
                    blocks.put(center.relative(direction), Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, level));
                }
                System.out.printf("F %d %d %s%n", mask, combination, biome.shouldFreeze(world, center));
            }
        }
        System.out.println("END_RESULT");
    }
}
