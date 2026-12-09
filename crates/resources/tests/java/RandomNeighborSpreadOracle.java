import java.lang.reflect.Proxy;
import java.util.*;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.*;
import net.minecraft.util.valueproviders.*;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.feature.RandomNeighborSpreadFeature;
import net.minecraft.world.level.levelgen.feature.stateproviders.BlockStateProvider;

public class RandomNeighborSpreadOracle {
  static BlockState initial(int profile, BlockPos p) {
    int v = Math.floorMod(p.getX()*3 + p.getY()*7 + p.getZ()*11, 13);
    if (profile > 0 && v == 0) return Blocks.STONE.defaultBlockState();
    if (profile > 1 && v == 1) return Blocks.GLOWSTONE.defaultBlockState();
    return Blocks.AIR.defaultBlockState();
  }

  public static void main(String[] args) {
    var out = System.out;
    SharedConstants.tryDetectVersion();
    Bootstrap.bootStrap();
    var glowstone = Blocks.GLOWSTONE.defaultBlockState();
    out.println("E " + glowstone.isSolid() + " " + glowstone.hasBlockEntity() + " "
      + PoiTypes.hasPoi(glowstone) + " " + glowstone.getPostProcessPos(null,BlockPos.ZERO)
      + " " + Blocks.GLOWSTONE.getClass().getName());
    int index = 0;
    for (int profile=0; profile<3; profile++)
      for (int kind=0; kind<2; kind++)
        for (int restricted=0; restricted<2; restricted++)
          for (long seed : new long[]{0, 42, -1}) {
            var changes = new HashMap<BlockPos,BlockState>();
            var writes = new ArrayList<BlockPos>();
            int currentProfile=profile, currentRestricted=restricted;
            var world=(WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
              new Class[]{WorldGenLevel.class}, (o,m,a)->{
                var p=(BlockPos)a[0];
                var state=changes.getOrDefault(p,initial(currentProfile,p));
                return switch(m.getName()) {
                  case "getBlockState" -> state;
                  case "isStateAtPosition" -> ((Predicate<BlockState>)a[1]).test(state);
                  case "setBlock" -> {
                    if(currentRestricted==0) {
                      changes.put(p.immutable(),(BlockState)a[1]);
                      writes.add(p.immutable());
                    }
                    yield currentRestricted==0;
                  }
                  default -> throw new UnsupportedOperationException(m.getName());
                };
              });
            var accepted = kind==0
              ? HolderSet.direct(Blocks.GLOWSTONE.builtInRegistryHolder())
              : HolderSet.direct(Blocks.GLOWSTONE.builtInRegistryHolder(),Blocks.STONE.builtInRegistryHolder());
            var feature = new RandomNeighborSpreadFeature(
              BlockStateProvider.holderOf(Blocks.GLOWSTONE), accepted,
              BlockPredicate.matchesBlocks(Blocks.AIR), ConstantInt.of(1500),
              TrapezoidInt.of(-7,7,0), UniformInt.of(-11,0));
            var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
            boolean result=feature.place(world,null,random,BlockPos.ZERO);
            out.printf("C %d %d %d %d %d %s %d%n",index++,profile,kind,restricted,seed,result,random.nextLong());
            for(var p:writes)out.printf("B %d %d %d%n",p.getX(),p.getY(),p.getZ());
          }
  }
}
