import java.util.TreeMap;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.Blocks;

public class ChorusLightOracle {
    public static void main(String[] args) {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        for(var block:new net.minecraft.world.level.block.Block[]{Blocks.CHORUS_PLANT,Blocks.CHORUS_FLOWER}) {
            for(var state:block.getStateDefinition().getPossibleStates()) {
                var props=new TreeMap<String,String>();
                state.getValues().forEach(e -> props.put(e.property().getName(),e.valueName()));
                var values=new StringBuilder();
                props.forEach((key,value) -> values.append(key).append('=').append(value).append(';'));
                System.out.printf("S %s %s %d %d %s %s %s %s %s %s%n",block==Blocks.CHORUS_PLANT?"plant":"flower",
                    values,state.getLightDampening(),state.getLightEmission(),state.useShapeForLightOcclusion(),
                    state.canOcclude(),state.canBeReplaced(),state.hasBlockEntity(),PoiTypes.hasPoi(state),
                    state.getPostProcessPos(null,BlockPos.ZERO)!=null);
            }
        }
    }
}
