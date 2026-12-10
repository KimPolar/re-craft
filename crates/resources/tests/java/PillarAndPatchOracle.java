import java.lang.reflect.Proxy;
import java.util.*;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.util.RandomSource;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.feature.*;
import net.minecraft.world.level.levelgen.feature.stateproviders.*;
import net.minecraft.world.level.levelgen.placement.PlacedFeature;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import com.mojang.serialization.MapCodec;

public class PillarAndPatchOracle {
 static String key(BlockState state){
  var props=new TreeMap<String,String>();state.getValues().forEach(e->props.put(e.property().getName(),e.valueName()));
  var result=new StringBuilder(net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
  props.forEach((k,v)->result.append(k).append('=').append(v).append(';'));return result.toString();
 }
 static BlockState initial(int profile,BlockPos p){
  if(p.getY()<0||p.getY()>=16)return Blocks.VOID_AIR.defaultBlockState();
  if(p.getY()<=1||p.getX()<0||p.getX()>=15||p.getZ()<0||p.getZ()>=15)return Blocks.STONE.defaultBlockState();
  if(profile==1&&p.getY()==5)return Blocks.STONE.defaultBlockState();
  if(profile==2&&Math.floorMod(p.getX()*13+p.getY()*7+p.getZ()*3,11)==0)return Blocks.STONE.defaultBlockState();
  return Blocks.AIR.defaultBlockState();
 }
 static WorldGenLevel world(int profile,boolean limited,List<String> events){
  var blocks=new HashMap<BlockPos,BlockState>();
  return (WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),new Class[]{WorldGenLevel.class},(object,method,args)->{
   if(method.getName().equals("getMinY"))return 0;
   if(method.getName().equals("getHeight")&&(args==null||args.length==0))return 16;
   var p=(BlockPos)args[0];var before=blocks.getOrDefault(p,initial(profile,p));
   return switch(method.getName()){
    case "getBlockState" -> before;
    case "isStateAtPosition" -> ((Predicate<BlockState>)args[1]).test(before);
    case "isOutsideBuildHeight" -> p.getY()<0||p.getY()>=16;
    case "setBlock" -> {
     var state=(BlockState)args[1];boolean accepted=p.getY()>=0&&p.getY()<16&&(!limited||(Math.abs(p.getX()-8)<=1&&Math.abs(p.getZ()-8)<=1));
     events.add("W "+p.getX()+" "+p.getY()+" "+p.getZ()+" "+key(state)+" "+args[2]+" "+accepted);
     if(accepted)blocks.put(p.immutable(),state);yield accepted;
    }
    default -> throw new UnsupportedOperationException(method.toString());
   };
  });
 }
 public static void main(String[] args){
  var out=System.out;SharedConstants.tryDetectVersion();Bootstrap.bootStrap();
  var generator=WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup()).get(LevelStem.NETHER).orElseThrow().generator();
  var canReplace=BlockPredicate.matchesBlocks(Blocks.AIR,Blocks.VOID_AIR);
  for(int direction=0;direction<3;direction++)for(int chance=0;chance<3;chance++)for(boolean cap:new boolean[]{false,true})
   for(boolean rule:new boolean[]{false,true})for(int profile=0;profile<3;profile++)for(boolean limited:new boolean[]{false,true})for(long seed:new long[]{0,8,42}){
    var events=new ArrayList<String>();var level=world(profile,limited,events);
    Feature marker=new Feature(){public MapCodec<? extends Feature> codec(){return null;}
     public boolean place(WorldGenLevel w,net.minecraft.world.level.chunk.ChunkGenerator g,RandomSource r,BlockPos p){events.add("K "+p.getX()+" "+p.getY()+" "+p.getZ()+" "+r.nextInt(101));return true;}};
    var capFeature=cap?Optional.of(Holder.direct(new PlacedFeature(Holder.direct(marker),List.of()))):Optional.<Holder<PlacedFeature>>empty();
    BlockStateProvider provider=rule?RuleBasedStateProvider.ifTrueThenProvide(BlockPredicate.not(BlockPredicate.matchesBlocks(new Vec3i(0,-1,0),List.of(Blocks.AIR,Blocks.VOID_AIR))),Blocks.BASALT):BlockStateProvider.of(Blocks.BASALT);
    var pillar=new SingleBlockPillarFeature(Holder.direct(provider),canReplace,new Direction[]{Direction.DOWN,Direction.UP,Direction.EAST}[direction],new float[]{0.0f,0.5f,1.0f}[chance],capFeature);
    var random=new WorldgenRandom(new XoroshiroRandomSource(seed));
    boolean result=pillar.place(level,generator,random,new BlockPos(8,8,8));
    out.printf("C P %d %d %s %d %s %d %s %d %s%n",direction,chance,cap,profile,limited,seed,result,random.nextLong(),rule);
    for(var event:events)out.println(event);
   }
  for(int size=0;size<3;size++)for(int projection:new int[]{0,1,3})for(boolean rule:new boolean[]{false,true})
   for(int profile=0;profile<3;profile++)for(boolean limited:new boolean[]{false,true})for(long seed:new long[]{0,8,42}){
    var events=new ArrayList<String>();var level=world(profile,limited,events);
    IntProvider count=switch(size){case 0->ConstantInt.of(1);case 1->ConstantInt.of(3);default->UniformInt.of(1,3);};
    var provider=rule?RuleBasedStateProvider.ifTrueThenProvide(BlockPredicate.not(BlockPredicate.matchesBlocks(new Vec3i(0,-1,0),List.of(Blocks.AIR,Blocks.VOID_AIR))),Blocks.BASALT):BlockStateProvider.of(Blocks.BASALT);
    var patch=new ProjectedRandomPatchySquare(Holder.direct(provider),canReplace,count,projection);
    var random=new WorldgenRandom(new XoroshiroRandomSource(seed));
    boolean result=patch.place(level,generator,random,new BlockPos(8,8,8));
    out.printf("C S %d %d %s %d %s %d %s %d false%n",size,projection,rule,profile,limited,seed,result,random.nextLong());
    for(var event:events)out.println(event);
   }
 }
}
