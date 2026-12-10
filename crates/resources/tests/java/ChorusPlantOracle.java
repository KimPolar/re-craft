import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.ChorusPlantFeature;

public class ChorusPlantOracle {
    static String key(BlockState state) {
        var properties = new TreeMap<String,String>();
        state.getValues().forEach(e -> properties.put(e.property().getName(),e.valueName()));
        var text = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        properties.forEach((name,value) -> text.append(name).append('=').append(value).append(';'));
        return text.toString();
    }
    public static void main(String[] args) throws Exception {
        var out=System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var bind=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class); bind.setAccessible(true);
        out.print("D"); for(var direction:Direction.Plane.HORIZONTAL) out.print(" " + direction.getName()); out.println();
        for(int mode=0;mode<11;mode++)for(long seed:new long[]{-1,0,1,2,3,8,42,99,12345,987654321}) {
            final int testMode=mode;
            bind.invoke(Blocks.END_STONE.builtInRegistryHolder(),mode==1||mode==9?List.of():List.of(BlockTags.SUPPORTS_CHORUS_PLANT));
            bind.invoke(Blocks.STONE.builtInRegistryHolder(),mode==9?List.of(BlockTags.SUPPORTS_CHORUS_PLANT):List.of());
            var blocks=new HashMap<BlockPos,BlockState>();
            if(mode==2)blocks.put(new BlockPos(0,1,0),Blocks.STONE.defaultBlockState());
            if(mode==3)blocks.put(new BlockPos(1,2,0),Blocks.STONE.defaultBlockState());
            if(mode==4)blocks.put(new BlockPos(0,3,0),Blocks.STONE.defaultBlockState());
            if(mode==5)for(int x=-3;x<=3;x++)for(int z=-3;z<=3;z++)
                if((x*7+z*11)%9==0)blocks.put(new BlockPos(x,3,z),Blocks.STONE.defaultBlockState());
            if(mode==9)blocks.put(new BlockPos(0,0,0),Blocks.STONE.defaultBlockState());
            var events=new ArrayList<String>();
            WorldGenLevel level=(WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class[]{WorldGenLevel.class},(object,method,a)-> {
                    return switch(method.getName()) {
                        case "getBlockState", "isEmptyBlock" -> {
                            var pos=(BlockPos)a[0];
                            var state=blocks.getOrDefault(pos,pos.getY()==0?Blocks.END_STONE.defaultBlockState():Blocks.AIR.defaultBlockState());
                            yield method.getName().equals("isEmptyBlock")?state.isAir():state;
                        }
                        case "setBlock" -> {
                            var pos=((BlockPos)a[0]).immutable();var state=(BlockState)a[1];int flags=(int)a[2];
                            boolean accepted=testMode!=8&&(testMode!=6||pos.getX()>=0);
                            events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ() + " " + key(state) + " " + flags + " " + accepted);
                            if(accepted)blocks.put(pos,state);
                            yield accepted;
                        }
                        default -> throw new UnsupportedOperationException(method.toString());
                    };
                });
            RandomSource random=new WorldgenRandom(new XoroshiroRandomSource(seed));
            var origin=mode==10?new BlockPos(Integer.MAX_VALUE,1,Integer.MIN_VALUE):new BlockPos(0,1,0);
            boolean placed=new ChorusPlantFeature().place(level,null,random,origin);
            out.printf("C %d %d %s %d%n",mode,seed,placed,random.nextLong());
            events.forEach(out::println);
        }
    }
}
