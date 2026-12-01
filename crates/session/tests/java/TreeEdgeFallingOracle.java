import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.material.Fluid;

public class TreeEdgeFallingOracle {
  public static void main(String[] args) {
    var out=System.out; SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
    var level=(LevelReader)Proxy.newProxyInstance(LevelReader.class.getClassLoader(),new Class[]{LevelReader.class},(o,m,a)->{throw new AssertionError(m.toString());});
    var blocks=new Block[]{Blocks.SAND,Blocks.RED_SAND,Blocks.GRAVEL,Blocks.CLAY,
      Blocks.COAL_ORE,Blocks.DEEPSLATE_COAL_ORE,Blocks.IRON_ORE,Blocks.DEEPSLATE_IRON_ORE,
      Blocks.COPPER_ORE,Blocks.DEEPSLATE_COPPER_ORE,Blocks.GOLD_ORE,Blocks.DEEPSLATE_GOLD_ORE,
      Blocks.EMERALD_ORE,Blocks.DEEPSLATE_EMERALD_ORE,Blocks.LAPIS_ORE,Blocks.DEEPSLATE_LAPIS_ORE,
      Blocks.DIAMOND_ORE,Blocks.DEEPSLATE_DIAMOND_ORE,Blocks.NETHER_GOLD_ORE,Blocks.NETHER_QUARTZ_ORE,
      Blocks.RAW_IRON_BLOCK,Blocks.RAW_COPPER_BLOCK,Blocks.RAW_GOLD_BLOCK};
    var neighbors=new Block[]{Blocks.AIR,Blocks.STONE,Blocks.OAK_LOG};
    for(int kind=0;kind<blocks.length;kind++) for(Direction dir:Direction.values()) for(int n=0;n<neighbors.length;n++) {
      var events=new ArrayList<String>();
      var ticks=(ScheduledTickAccess)Proxy.newProxyInstance(ScheduledTickAccess.class.getClassLoader(),new Class[]{ScheduledTickAccess.class},(o,m,a)->{
        if(m.getName().equals("scheduleTick")){if(!new BlockPos(8,8,8).equals(a[0]))throw new AssertionError("unexpected tick position");events.add((a[1] instanceof Fluid ? "F:"+BuiltInRegistries.FLUID.getKey((Fluid)a[1]):"B:"+BuiltInRegistries.BLOCK.getKey((Block)a[1]))+":"+a[2]);return null;}
        throw new AssertionError(m.toString());
      });
      var state=blocks[kind].defaultBlockState(); var pos=new BlockPos(8,8,8); var random=RandomSource.create(42);
      if(kind>=3 && (state.hasBlockEntity() || !state.getFluidState().isEmpty()))throw new AssertionError("unexpected inert block effects");
      var updated=state.updateShape(level,ticks,pos,dir,pos.relative(dir),neighbors[n].defaultBlockState(),random);
      if(random.nextLong()!=RandomSource.create(42).nextLong())throw new AssertionError("unexpected RNG use");
      out.printf("F %d %s %d %s %s%n",kind,dir.getSerializedName(),n,updated==state,events.isEmpty()?"-":String.join(",",events));
    }
  }
}
