import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.Blocks;

public class EndGatewayLightOracle {
    public static void main(String[] args) {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var state = Blocks.END_GATEWAY.defaultBlockState();
        System.out.printf("S %d %d %s %s %s %s %s %s%n",
            state.getLightDampening(), state.getLightEmission(),
            state.useShapeForLightOcclusion(), state.canOcclude(), state.canBeReplaced(),
            state.hasBlockEntity(), PoiTypes.hasPoi(state),
            state.getPostProcessPos(null, BlockPos.ZERO) != null);
    }
}
