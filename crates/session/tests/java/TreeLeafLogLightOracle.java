import java.util.List;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.lighting.LightEngine;

/** Validate every dry source leaf state and generated log axis used below. */
public class TreeLeafLogLightOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int checked = 0;
        var rows = new StringBuilder();
        for (var leaves : List.of(Blocks.OAK_LEAVES, Blocks.DARK_OAK_LEAVES,
                Blocks.BIRCH_LEAVES, Blocks.AZALEA_LEAVES, Blocks.FLOWERING_AZALEA_LEAVES)) {
            for (var source : leaves.getStateDefinition().getPossibleStates()) {
                if (source.getValue(BlockStateProperties.WATERLOGGED)) continue;
                if (source.hasBlockEntity() || PoiTypes.hasPoi(source)
                        || source.getPostProcessPos(null, BlockPos.ZERO) != null
                        || !source.getFluidState().isEmpty()) {
                    throw new AssertionError("unsupported leaf effects: " + source);
                }
                for (var log : List.of(Blocks.OAK_LOG, Blocks.DARK_OAK_LOG, Blocks.BIRCH_LOG)) {
                    for (var target : log.getStateDefinition().getPossibleStates()) {
                        if (target.hasBlockEntity() || PoiTypes.hasPoi(target)
                                || target.getPostProcessPos(null, BlockPos.ZERO) != null
                                || !target.getFluidState().isEmpty()
                                || !LightEngine.hasDifferentLightProperties(source, target)) {
                            throw new AssertionError("unsupported light transition: " + source + " -> " + target);
                        }
                        rows.append(String.format("%s %d %s %s %s%n",
                            BuiltInRegistries.BLOCK.getKey(leaves),
                            source.getValue(BlockStateProperties.DISTANCE),
                            source.getValue(BlockStateProperties.PERSISTENT),
                            BuiltInRegistries.BLOCK.getKey(log),
                            target.getValue(BlockStateProperties.AXIS).getName()));
                        checked++;
                    }
                }
            }
        }
        if (checked != 630) throw new AssertionError("unexpected transition count: " + checked);
        Files.writeString(Path.of(args[0]), rows.toString());
    }
}
