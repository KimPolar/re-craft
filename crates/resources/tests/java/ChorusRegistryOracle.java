import java.util.TreeMap;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.Mirror;
import net.minecraft.world.level.block.Rotation;
import net.minecraft.world.level.block.state.BlockState;

public class ChorusRegistryOracle {
    static String properties(BlockState state) {
        var values=new TreeMap<String,String>();
        state.getValues().forEach(e -> values.put(e.property().getName(),e.valueName()));
        var result=new StringBuilder();
        values.forEach((name,value) -> result.append(name).append('=').append(value).append(';'));
        return result.isEmpty()?"-":result.toString();
    }
    public static void main(String[] args) {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        for(var block:new net.minecraft.world.level.block.Block[]{Blocks.CHORUS_PLANT,Blocks.CHORUS_FLOWER,Blocks.END_GATEWAY}) {
            var id=BuiltInRegistries.BLOCK.getKey(block);
            System.out.printf("D %s %s %s%n",id,properties(block.defaultBlockState()),block.defaultBlockState().hasBlockEntity());
            for(var state:block.getStateDefinition().getPossibleStates()) {
                System.out.printf("S %s %s %s%n",id,properties(state),state.hasBlockEntity());
                for(var mirror:Mirror.values()) for(var rotation:Rotation.values())
                    System.out.printf("T %s %d %d %s %s%n",id,mirror.ordinal(),rotation.ordinal(),
                            properties(state),properties(state.mirror(mirror).rotate(rotation)));
            }
        }
    }
}
