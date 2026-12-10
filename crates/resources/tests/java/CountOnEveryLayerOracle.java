import java.lang.reflect.Field;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.Holder;
import net.minecraft.core.BlockPos;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.feature.Feature;
import net.minecraft.world.level.levelgen.placement.*;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import com.mojang.serialization.MapCodec;

public class CountOnEveryLayerOracle {
  static class Context extends PlacementContext {
    int profile;
    Map<BlockPos,BlockState> changes;
    Context() { super(null,null,Optional.empty()); }
    @Override public int getMinY() { return 0; }
    BlockState initial(BlockPos p) {
      int x=p.getX(), y=p.getY(), z=p.getZ();
      if(y==0) return Blocks.BEDROCK.defaultBlockState();
      if(y>0 && y<=3) return Blocks.STONE.defaultBlockState();
      if(profile>=1 && y>=6 && y<=7 && Math.floorMod(x*3+z*7,5)!=0)
        return Blocks.STONE.defaultBlockState();
      if(profile>=2 && y==9 && Math.floorMod(x+z,3)==0)
        return Blocks.WATER.defaultBlockState();
      if(profile>=2 && y==10 && Math.floorMod(x+z,3)==1)
        return Blocks.LAVA.defaultBlockState();
      return Blocks.AIR.defaultBlockState();
    }
    @Override public BlockState getBlockState(BlockPos p) {
      return changes.getOrDefault(p,initial(p));
    }
    @Override public int getHeight(Heightmap.Types type,int x,int z) {
      if(type!=Heightmap.Types.MOTION_BLOCKING) throw new AssertionError(type);
      for(int y=15;y>=0;y--) if(!getBlockState(new BlockPos(x,y,z)).isAir())return y+1;
      return 0;
    }
  }
  public static void main(String[] args) throws Exception {
    var out=System.out; SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
    var generator=WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup())
      .get(LevelStem.NETHER).orElseThrow().generator();
    Field field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe");field.setAccessible(true);
    var unsafe=(sun.misc.Unsafe)field.get(null);
    for(int profile=0;profile<3;profile++)for(int kind=0;kind<4;kind++)for(int pipeline=0;pipeline<3;pipeline++)
      for(int mutate=0;mutate<2;mutate++)for(long seed:new long[]{0,42,-1}) {
        var world=(Context)unsafe.allocateInstance(Context.class);
        world.profile=profile;world.changes=new HashMap<>();
        IntProvider count=switch(kind) {
          case 0 -> ConstantInt.of(1);
          case 1 -> ConstantInt.of(3);
          case 2 -> UniformInt.of(0,3);
          default -> TrapezoidInt.of(0,4,0);
        };
        var random=new WorldgenRandom(new XoroshiroRandomSource(seed));
        var positions=new ArrayList<String>();int currentMutation=mutate;
        var level=(WorldGenLevel)java.lang.reflect.Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
          new Class[]{WorldGenLevel.class},(object,method,a)->switch(method.getName()) {
            case "getMinY" -> 0;
            case "getHeight" -> a==null || a.length==0 ? 16 : world.getHeight((Heightmap.Types)a[0],(int)a[1],(int)a[2]);
            case "getBlockState" -> world.getBlockState((BlockPos)a[0]);
            default -> throw new UnsupportedOperationException(method.toString());
          });
        Feature feature=new Feature() {
          public MapCodec<? extends Feature> codec(){return null;}
          public boolean place(WorldGenLevel level,net.minecraft.world.level.chunk.ChunkGenerator generator,
                               net.minecraft.util.RandomSource rng,BlockPos p) {
            positions.add(p.getX()+" "+p.getY()+" "+p.getZ()+" "+rng.nextInt(101));
            if(currentMutation!=0)world.changes.put(p.immutable(),Blocks.STONE.defaultBlockState());
            return true;
          }
        };
        var modifiers=new ArrayList<PlacementModifier>();
        modifiers.add(new CountOnEveryLayerPlacement(count));
        if(pipeline==1)modifiers.add(InSquarePlacement.spread());
        if(pipeline==2)modifiers.add(new CountOnEveryLayerPlacement(ConstantInt.of(1)));
        var placed=new PlacedFeature(Holder.direct(feature),modifiers);
        new FeaturePlacer(level,generator).place(placed,random,new BlockPos(8,0,8));
        out.printf("C %d %d %d %d %d %d%n",profile,kind,pipeline,mutate,seed,random.nextLong());
        for(var position:positions)out.println("P "+position);
      }
  }
}
