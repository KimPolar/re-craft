import java.lang.reflect.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blending.Blender;
import net.minecraft.world.level.levelgen.densityfunction.DensityVolume;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.levelgen.material.rule.*;
import net.minecraft.world.level.levelgen.material.MaterialRuleContext;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.TerrainAdjustment;
import net.minecraft.world.level.levelgen.structure.pools.JigsawJunction;
import net.minecraft.world.level.levelgen.structure.pools.StructureTemplatePool;
import com.mojang.serialization.MapCodec;
import net.minecraft.world.level.dimension.LevelStem;

public class TerrainChunkOracle {
  static java.io.PrintStream output;
  static final IdentityHashMap<BlockState,Integer> palette=new IdentityHashMap<>();
  static String key(BlockState state) {
    var properties=new TreeMap<String,String>();
    state.getValues().forEach(entry->properties.put(entry.property().getName(),entry.valueName()));
    var result=new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
    for(var e:properties.entrySet())result.append(e.getKey()).append('=').append(e.getValue()).append(';');
    return result.toString();
  }
  static int stateIndex(BlockState state) {
    Integer index=palette.get(state);if(index!=null)return index;
    int next=palette.size();palette.put(state,next);output.println("L "+next+" "+key(state));return next;
  }
  static Method method(String name) {
    var m=Arrays.stream(NoiseBasedChunkGenerator.class.getDeclaredMethods()).filter(x->x.getName().equals(name)).findFirst().orElseThrow();
    m.setAccessible(true);return m;
  }
  static void dump(String stage,ProtoChunk chunk,int min,int height) {
    output.println("S "+stage);
    if (Boolean.getBoolean("recraft.heightmaps")) {
      for (var entry:chunk.getHeightmaps()) {
        var line=new StringBuilder("H ").append(entry.getKey());
        for(int z=0;z<16;z++)for(int x=0;x<16;x++)line.append(' ').append(entry.getValue().getFirstAvailable(x,z));
        output.println(line);
        var raw=new StringBuilder("W ").append(entry.getKey());
        for(long word:entry.getValue().getRawData())raw.append(' ').append(Long.toUnsignedString(word,16));
        output.println(raw);
      }
      return;
    }
    var pos=new BlockPos.MutableBlockPos();
    for(int z=0;z<16;z++)for(int x=0;x<16;x++) {
      var row=new StringBuilder();
      for(int y=min;y<min+height;y++) {
        var state=chunk.getBlockState(pos.set(chunk.getPos().getBlockX(x),y,chunk.getPos().getBlockZ(z)));
        if(y>min)row.append(',');row.append(stateIndex(state));
      }
      output.println("P "+x+" "+z+" "+row);
    }
    var scheduled=new BitSet(256*height);var lists=chunk.getPostProcessing();
    for(int section=0;section<lists.length;section++)if(lists[section]!=null)for(short packed:lists[section]) {
      var p=ProtoChunk.unpackOffsetCoordinates(packed,chunk.getSectionYFromSectionIndex(section),chunk.getPos());
      int y=p.getY()-min;if(y>=0 && y<height)scheduled.set(((p.getZ()&15)*16+(p.getX()&15))*height+y);
    }
    var words=scheduled.toLongArray();var line=new StringBuilder("F");for(long word:words)line.append(' ').append(Long.toUnsignedString(word,16));output.println(line);
    for(int section=0;section<lists.length;section++)if(lists[section]!=null) {
      var ordered=new StringBuilder("O ").append(section);
      for(short packed:lists[section])ordered.append(' ').append(Short.toUnsignedInt(packed));
      output.println(ordered);
    }
  }
  public static void main(String[] args)throws Exception {
    var out=System.out;output=out;SharedConstants.tryDetectVersion();Bootstrap.bootStrap();
    var bind=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class);bind.setAccessible(true);bind.invoke(Blocks.BEDROCK.builtInRegistryHolder(),List.of(BlockTags.UNCARVABLE));
    String tagsPath=System.getProperty("recraft.heightmapTags");
    if(tagsPath!=null) for(String line:java.nio.file.Files.readAllLines(java.nio.file.Path.of(tagsPath))) {
      String[] f=line.split(" ");var block=BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse(f[0]));
      var tags=new ArrayList<net.minecraft.tags.TagKey<Block>>();
      if(f[1].equals("1"))tags.add(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP);
      if(f[2].equals("1"))tags.add(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES);
      if(block==Blocks.BEDROCK)tags.add(BlockTags.UNCARVABLE);
      bind.invoke(block.builtInRegistryHolder(),tags);
    }
    var registries=VanillaRegistries.createWorldLookup();
    var dimensions=WorldPresets.createNormalWorldDimensions(registries);
    for(int arg=0;arg<args.length;arg+=4){
    var dimension=switch(args[arg]) {case "overworld","custom","beard_thin","beard_box","bury","encapsulate"->LevelStem.OVERWORLD;case "nether"->LevelStem.NETHER;case "end"->LevelStem.END;default->throw new IllegalArgumentException(args[arg]);};
    var stem=dimensions.get(dimension).orElseThrow();
    var generator=(NoiseBasedChunkGenerator)stem.generator();var settings=generator.generatorSettings().value();
    MaterialRule rule=settings.materialRule().value();
    if(args[arg].equals("custom"))rule=new MaterialRule() {
      public MapCodec<? extends MaterialRule> codec(){return null;}
      public RuleEvaluator compile(MaterialRuleContext c){return (x,y,z)->y>=-60?Blocks.WATER.defaultBlockState():null;}
    };
    long seed=Long.parseLong(args[arg+1]);int cx=Integer.parseInt(args[arg+2]),cz=Integer.parseInt(args[arg+3]);
    var random=RandomState.create(registries.lookupOrThrow(Registries.NOISE),seed,settings);
    var resolver=generator.getBiomeSource().createUncachedResolver(random);
    var plains=registries.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
    var ids=new IdMapper<Holder<Biome>>();registries.lookupOrThrow(Registries.BIOME).listElements().forEach(ids::add);
    var palette=new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),Blocks.AIR.defaultBlockState(),null,Strategy.createForBiomes(ids),plains,null);
    var dim=stem.type().value();var height=LevelHeightAccessor.create(dim.minY(),dim.height());
    var biomeChunks=new HashMap<ChunkPos,ProtoChunk>();
    // Match the caller's X-then-Z biome generation order. Surface generation
    // must read those stored palettes, just like WorldGenRegion's manager.
    for(int x=cx-1;x<=cx+1;x++)for(int z=cz-1;z<=cz+1;z++) {
      var pos=new ChunkPos(x,z);var biomeChunk=new ProtoChunk(pos,UpgradeData.EMPTY,height,palette,null);
      biomeChunk.fillBiomesFromNoise(resolver);biomeChunk.setPersistedStatus(ChunkStatus.BIOMES);biomeChunks.put(pos,biomeChunk);
    }
    var biomeManager=new BiomeManager((x,y,z)-> {
      var pos=new ChunkPos(Math.floorDiv(x,4),Math.floorDiv(z,4));
      var biomeChunk=biomeChunks.get(pos);
      if(biomeChunk==null)throw new AssertionError("missing biome chunk "+pos);
      return biomeChunk.getNoiseBiome(x,y,z);
    },BiomeManager.obfuscateSeed(seed));
    var chunk=biomeChunks.get(new ChunkPos(cx,cz));
    var probe=new ProtoChunk(new ChunkPos(cx,cz),UpgradeData.EMPTY,height,palette,null);
    int bx=cx*16,bz=cz*16,lo=dim.minY(),hi=lo+dim.height();
    for(var p:List.of(new BlockPos(bx-1,lo,bz-1),new BlockPos(bx,lo+15,bz),
        new BlockPos(bx-1,lo,bz-1),new BlockPos(bx+2,lo+16,bz+3),
        new BlockPos(bx,lo-1,bz),new BlockPos(bx,hi,bz)))probe.markPosForPostProcessing(p);
    output.println("QBEGIN");
    var probeLists=probe.getPostProcessing();
    for(int section=0;section<probeLists.length;section++)if(probeLists[section]!=null) {
      var line=new StringBuilder("Q ").append(section);
      for(short packed:probeLists[section])line.append(' ').append(packed);
      output.println(line);
    }
    var ns=settings.noiseSettings().clampToHeightAccessor(height);
    var picker=(Aquifer.FluidPicker)(x,y,z)->y<Math.min(-54,settings.seaLevel())?new Aquifer.FluidStatus(-54,Blocks.LAVA.defaultBlockState()):new Aquifer.FluidStatus(settings.seaLevel(),settings.defaultFluid());
    var volume=new DensityVolume(16,ns.height(),16,cx*16,ns.minY(),cz*16);
    Beardifier beardifier=null;
    if(!List.of("overworld","custom","nether","end").contains(args[arg])) {
      var box=new BoundingBox(bx+3,56,bz+2,bx+12,70,bz+13);
      var rigid=new Beardifier.Rigid(box,TerrainAdjustment.valueOf(args[arg].toUpperCase(Locale.ROOT)),2);
      var junction=new JigsawJunction(bx+14,63,bz+8,0,StructureTemplatePool.Projection.RIGID);
      var junctionBox=new BoundingBox(bx+14,63,bz+8,bx+14,63,bz+8);
      var affected=BoundingBox.encapsulating(box,junctionBox).inflatedBy(24);
      beardifier=new Beardifier(List.of(rigid),List.of(junction),affected);
    }
    try(var noise=new NoiseChunk(random,beardifier,settings,picker,Blender.empty(),volume)) {
      method("doFill").invoke(generator,noise,chunk);
      dump("noise",chunk,dim.minY(),dim.height());
      method("buildSurface").invoke(generator,chunk,noise,random,biomeManager,generator.getBiomeSource().possibleBiomes(),rule);
      dump("surface",chunk,dim.minY(),dim.height());
      method("generateCarvers").invoke(generator,chunk,Blender.empty(),noise,random,biomeManager,null,rule);
      dump("carvers",chunk,dim.minY(),dim.height());
      if (Boolean.getBoolean("recraft.primeFinalHeightmaps")) {
        Heightmap.primeHeightmaps(chunk, EnumSet.of(Heightmap.Types.WORLD_SURFACE,
          Heightmap.Types.OCEAN_FLOOR, Heightmap.Types.MOTION_BLOCKING,
          Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
        dump("terrain",chunk,dim.minY(),dim.height());
      }
    }
    }
    for(var block:BuiltInRegistries.BLOCK)out.println("R "+key(block.defaultBlockState()));
  }
}
