import java.nio.file.Path;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.RegistryAccess;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.TheEndGatewayBlockEntity;

public class EndGatewayNbtOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int index=0;
        for(var pos:new BlockPos[]{new BlockPos(8,8,8),new BlockPos(-17,-64,1024)})
            for(boolean exit:new boolean[]{false,true})for(boolean exact:new boolean[]{false,true}) {
                var entity=new TheEndGatewayBlockEntity(pos,Blocks.END_GATEWAY.defaultBlockState());
                if(exit)entity.setExitPosition(new BlockPos(100,50,0),exact);
                NbtIo.write(entity.saveWithFullMetadata(RegistryAccess.EMPTY),Path.of(args[0]).resolve(index++ + ".nbt"));
            }
    }
}
