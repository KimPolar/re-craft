import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.IronBarsBlock;

public class IronBarsLightOracle {
    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (var state : Blocks.IRON_BARS.getStateDefinition().getPossibleStates()) {
            out.printf("S %s %s %s %s %s %d %d %s %s %s %s %s %s%n",
                state.getValue(IronBarsBlock.NORTH), state.getValue(IronBarsBlock.SOUTH),
                state.getValue(IronBarsBlock.EAST), state.getValue(IronBarsBlock.WEST),
                state.getValue(IronBarsBlock.WATERLOGGED), state.getLightDampening(),
                state.getLightEmission(), state.useShapeForLightOcclusion(), state.canOcclude(),
                state.canBeReplaced(), state.hasBlockEntity(), PoiTypes.hasPoi(state),
                state.getPostProcessPos(null, BlockPos.ZERO) != null);
        }
    }
}
