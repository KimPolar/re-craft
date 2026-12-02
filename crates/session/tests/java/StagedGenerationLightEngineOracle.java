import java.nio.file.*;
import java.util.*;
import java.util.function.BiConsumer;
import com.google.gson.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.*;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.lighting.*;
import net.minecraft.world.level.material.FluidState;

public class StagedGenerationLightEngineOracle implements LightChunkGetter, BlockGetter {
    final Map<ChunkPos, TestChunk> chunks = new HashMap<>();
    final Map<BlockPos, BlockState> edits = new HashMap<>();
    boolean mixed;
    boolean magmaOnly;
    boolean portalSources;
    boolean wide;
    boolean lateFar;
    boolean emptyEast;
    boolean emptyWest;
    boolean sparseEast;
    boolean sparseColumn;
    boolean sparseShadow;
    boolean sparseMany;
    boolean isolated;
    boolean blockCase;
    boolean stairCase;
    boolean stairSky;
    boolean tallSky;
    public int getMinY(){ return 0; }
    public int getHeight(){ return tallSky ? 64 : 16; }
    public BlockGetter getLevel(){ return this; }
    public LightChunk getChunkForLighting(int x,int z){ return chunks.get(new ChunkPos(x,z)); }
    public BlockEntity getBlockEntity(BlockPos p){ return null; }
    public BlockState getBlockState(BlockPos p){
        if(edits.containsKey(p)) return edits.get(p);
        if(isolated) return p.equals(new BlockPos(0,0,0)) ? Blocks.STONE.defaultBlockState() : Blocks.AIR.defaultBlockState();
        if(blockCase && p.getY()==10 && p.getZ()==8 && (p.getX()==12 || p.getX()==14)) return Blocks.TORCH.defaultBlockState();
        if(sparseEast && ((sparseShadow && p.getY()==11 && ((p.getX()==16 && p.getZ()==8) || (sparseMany && ((p.getX()==16 && p.getZ()==9) || (p.getX()==17 && p.getZ()==8))))) || (!sparseShadow && p.getY()==0 && ((sparseColumn && p.getX()==16 && p.getZ()==8) || (!sparseColumn && p.getX()==31 && p.getZ()==0))))) return Blocks.STONE.defaultBlockState();
        if(emptyEast && Math.floorDiv(p.getX(),16)==1 && Math.floorDiv(p.getZ(),16)==0) return Blocks.AIR.defaultBlockState();
        if(emptyWest && Math.floorDiv(p.getX(),16)==-1 && Math.floorDiv(p.getZ(),16)==0) return Blocks.AIR.defaultBlockState();
        if(mixed && p.getX()==0 && p.getY()==10 && p.getZ()==8) return Blocks.TORCH.defaultBlockState();
        if(lateFar && p.getX()==31 && p.getY()==10 && p.getZ()==8) return Blocks.TORCH.defaultBlockState();
        if(magmaOnly && p.getX()==16 && p.getY()==8 && p.getZ()==8) return Blocks.WATER.defaultBlockState();
        if(!blockCase && !magmaOnly && !portalSources && p.getX()==17 && p.getY()==10 && p.getZ()==8) return Blocks.TORCH.defaultBlockState();
        if(p.getY()>=0 && p.getY()<8 && Math.abs(Math.floorDiv(p.getX(),16))<=((mixed || wide)?2:1) && Math.abs(Math.floorDiv(p.getZ(),16))<=((mixed || wide)?2:1)) return Blocks.STONE.defaultBlockState();
        return Blocks.AIR.defaultBlockState();
    }
    public FluidState getFluidState(BlockPos p){ return getBlockState(p).getFluidState(); }
    class TestChunk implements LightChunk {
        final int x,z;
        final ChunkSkyLightSources sources = new ChunkSkyLightSources(StagedGenerationLightEngineOracle.this);
        TestChunk(int x,int z){ this.x=x; this.z=z; }
        public BlockState getBlockState(BlockPos p){ return StagedGenerationLightEngineOracle.this.getBlockState(new BlockPos(x*16+Math.floorMod(p.getX(),16),p.getY(),z*16+Math.floorMod(p.getZ(),16))); }
        public FluidState getFluidState(BlockPos p){ return getBlockState(p).getFluidState(); }
        public BlockEntity getBlockEntity(BlockPos p){ return null; }
        public int getMinY(){ return 0; }
        public int getHeight(){ return 16; }
        public ChunkSkyLightSources getSkyLightSources(){ return sources; }
        public void findBlockLightSources(BiConsumer<BlockPos,BlockState> f){
            if(x==1 && z==0 && (magmaOnly || portalSources)) for(var entry:edits.entrySet())
                if(Math.floorDiv(entry.getKey().getX(),16)==1 && Math.floorDiv(entry.getKey().getZ(),16)==0 && entry.getValue().getLightEmission()>0) f.accept(entry.getKey(),entry.getValue());
            if(x==1 && z==0 && !blockCase && !magmaOnly && !portalSources && !emptyEast) f.accept(new BlockPos(17,10,8),Blocks.TORCH.defaultBlockState());
            if(x==0 && z==0 && blockCase && !stairSky){ f.accept(new BlockPos(12,10,8),Blocks.TORCH.defaultBlockState()); if(!stairCase)f.accept(new BlockPos(14,10,8),Blocks.TORCH.defaultBlockState()); }
            if(x==1 && z==0 && blockCase) for(var entry:edits.entrySet())
                if(Math.floorDiv(entry.getKey().getX(),16)==1 && Math.floorDiv(entry.getKey().getZ(),16)==0 && entry.getValue().getLightEmission()>0) f.accept(entry.getKey(),entry.getValue());
            if(x==1 && z==0 && lateFar) f.accept(new BlockPos(31,10,8),Blocks.TORCH.defaultBlockState());
            if(x==2 && z==0 && lateFar) f.accept(new BlockPos(33,10,8),Blocks.TORCH.defaultBlockState());
            if(x==1 && z==0 && edits.get(new BlockPos(16,7,8))==Blocks.MAGMA_BLOCK.defaultBlockState()) f.accept(new BlockPos(16,7,8),Blocks.MAGMA_BLOCK.defaultBlockState());
            var vine=edits.get(new BlockPos(16,10,8)); if(x==1 && z==0 && vine!=null && vine.getLightEmission()>0) f.accept(new BlockPos(16,10,8),vine);
            if(mixed && x==0 && z==0) f.accept(new BlockPos(0,10,8),Blocks.TORCH.defaultBlockState());
        }
    }
    static class FakeChunk extends ProtoChunk {
        LevelChunkSection section;
        FakeChunk(){ super(null,null,null,null,null); }
        @Override public int getMinY(){ return 0; }
        @Override public int getHeight(){ return 16; }
        @Override public LevelChunkSection getSection(int i){ return section; }
        @Override public int getHighestFilledSectionIndex(){ return 0; }
    }
    static void drain(LevelLightEngine e){ while(e.hasLightWork()) e.runLightUpdates(); }
    static JsonArray capture(LevelLightEngine e){ return capture(e,0,0); }
    static JsonArray capture(LevelLightEngine e,int chunkX){ return capture(e,chunkX,0); }
    static JsonArray capture(LevelLightEngine e,int chunkX,int chunkZ){
        var result=new JsonArray();
        for(var layer:new LightLayer[]{LightLayer.BLOCK,LightLayer.SKY}){
            var values=new JsonArray(); var listener=e.getLayerListener(layer);
            for(int y=-16;y<32;y++) for(int z=0;z<16;z++) for(int x=0;x<16;x++) values.add(listener.getLightValue(new BlockPos(chunkX*16+x,y,chunkZ*16+z)));
            result.add(values);
        }
        return result;
    }
    static JsonArray captureNearby(LevelLightEngine e,boolean all){
        if(!all)return capture(e);
        var result=new JsonArray();
        for(int z=-1;z<=1;z++)for(int x=0;x<=2;x++)result.add(capture(e,x,z));
        return result;
    }
    static JsonArray captureWide(LevelLightEngine e){
        var result=new JsonArray();
        for(int z=-2;z<=2;z++)for(int x=-2;x<=2;x++)result.add(capture(e,x,z));
        return result;
    }
    static JsonArray captureWideAllocation(LevelLightEngine e){
        var result=new JsonArray();
        for(int z=-2;z<=2;z++)for(int x=-2;x<=2;x++){
            var column=new JsonArray();
            for(var layer:new LightLayer[]{LightLayer.BLOCK,LightLayer.SKY}){
                var sections=new JsonArray();
                for(int y=-1;y<=1;y++)sections.add(e.getLayerListener(layer).getDataLayerData(SectionPos.of(x,y,z))!=null);
                column.add(sections);
            }
            result.add(column);
        }
        return result;
    }
    static JsonArray pendingSkyChecks(LevelLightEngine e)throws Exception{
        var engineField=LevelLightEngine.class.getDeclaredField("skyEngine"); engineField.setAccessible(true);
        var nodesField=LightEngine.class.getDeclaredField("blockNodesToCheck"); nodesField.setAccessible(true);
        var nodes=(it.unimi.dsi.fastutil.longs.LongOpenHashSet)nodesField.get(engineField.get(e));
        var order=new JsonArray(); var iterator=nodes.iterator();
        while(iterator.hasNext()){
            var p=BlockPos.of(iterator.nextLong()); var point=new JsonArray();
            point.add(p.getX()); point.add(p.getY()); point.add(p.getZ()); order.add(point);
        }
        return order;
    }
    static JsonArray captureMixed(LevelLightEngine e,boolean far){
        var result=new JsonArray(); result.add(capture(e,0)); result.add(capture(e,far?1:-1)); result.add(capture(e,far?-1:0,far?0:-1)); return result;
    }
    public static void main(String[] args)throws Exception {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var w=new StagedGenerationLightEngineOracle();
        var field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true); var unsafe=(sun.misc.Unsafe)field.get(null);
        boolean vineNoSky=args.length>1 && args[1].equals("tree_empty_vine_no_sky");
        boolean noSky=args.length>1 && (args[1].equals("tree_empty_no_sky") || vineNoSky);
        var engine=new LevelLightEngine(w,true,!noSky);
        if (Boolean.getBoolean("test.savedLight")) {
            var block = new byte[2048]; Arrays.fill(block, (byte)0x33);
            var sky = new byte[2048]; Arrays.fill(sky, (byte)0xff);
            engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(1,0,0), new DataLayer(block));
            if (!noSky) engine.queueSectionData(LightLayer.SKY, SectionPos.of(1,0,0), new DataLayer(sky));
        }
        boolean patchFreshWater=args.length>1 && args[1].equals("patch_fresh_clay_water");
        boolean pileFresh=args.length>1 && args[1].startsWith("pile_fresh_");
        boolean pileFreshEmpty=pileFresh && args[1].contains("_empty_");
        boolean freshWaterDripleaf=args.length>1 && args[1].equals("column_fresh_water_dripleaf");
        boolean freshWaterlogDripleaf=args.length>1 && args[1].equals("patch_fresh_waterlog_dripleaf");
        boolean freshDripleafSequence=args.length>1 && args[1].equals("patch_fresh_dripleaf_sequence");
        boolean oreActive=args.length>1 && args[1].equals("ore_active");
        boolean ore=args.length>1 && (args[1].equals("ore") || oreActive);
        boolean leafMany=args.length>1 && args[1].equals("leaf_active_many");
        boolean blockCase=args.length>1 && args[1].startsWith("block_incremental_");
        w.blockCase=blockCase;
        w.stairCase=blockCase && args[1].startsWith("block_incremental_stair_");
        w.stairSky=w.stairCase && args[1].contains("_sky_");
        boolean skyMany=args.length>1 && (args[1].equals("sky_inactive_many") || args[1].equals("sky_inactive_activate_many"));
        boolean skyActivate=args.length>1 && args[1].startsWith("sky_inactive_activate");
        w.tallSky=args.length>1 && args[1].equals("sky_inactive_activate_tall");
        boolean skyDark=args.length>1 && (args[1].equals("sky_inactive_dark") || args[1].equals("sky_inactive_activate_dark"));
        boolean skyShadow=args.length>1 && (args[1].equals("sky_inactive_shadow") || skyMany || (skyActivate && !skyDark));
        boolean vineActive=args.length>1 && args[1].startsWith("vine_active_");
        boolean vineSelf=vineActive && args[1].startsWith("vine_active_self_");
        boolean roomActive=vineActive && args[1].contains("_room_");
        boolean roomReadd=roomActive && args[1].endsWith("_air_then");
        boolean geodeActive=vineActive && args[1].contains("_geode_");
        boolean mineshaftActive=vineActive && args[1].contains("_mineshaft_");
        w.isolated=vineActive && (args[1].contains("_empty_room_") || args[1].contains("_empty_mineshaft_") || args[1].contains("_empty_geode_"));
        boolean kelpColumn=vineActive && args[1].contains("_kelp_");
        if(kelpColumn) for(var kelp:List.of(Blocks.KELP,Blocks.KELP_PLANT))
            for(var s:kelp.getStateDefinition().getPossibleStates()) {
                if(s.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(s) || s.getPostProcessPos(null,BlockPos.ZERO)!=null || s.isSolid() || !s.getFluidState().isSource() || s.getFluidState().getType()!=net.minecraft.world.level.material.Fluids.WATER)
                    throw new AssertionError("unsupported kelp state "+s);
                for(int level=0;level<=15;level++) {
                    var water=Blocks.WATER.defaultBlockState().setValue(net.minecraft.world.level.block.LiquidBlock.LEVEL,level);
                    if(LightEngine.hasDifferentLightProperties(water,s))throw new AssertionError("kelp light check "+s+" "+level);
                }
            }
        boolean plantActive=vineActive && args[1].contains("_plant_");
        if(plantActive) for(var name:List.of("short_grass","fern","bush","dandelion","poppy","blue_orchid","allium","azure_bluet","red_tulip","orange_tulip","white_tulip","pink_tulip","oxeye_daisy","cornflower","lily_of_the_valley","firefly_bush","closed_eyeblossom","sweet_berry_bush","short_dry_grass","tall_dry_grass","dead_bush","sunflower","tall_grass","large_fern","rose_bush","peony","lilac")) {
            var plant=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name));
            for(var s:plant.getStateDefinition().getPossibleStates()) if(s.getLightEmission()==0)
                for(var air:List.of(Blocks.AIR,Blocks.CAVE_AIR,Blocks.VOID_AIR))
                    if(LightEngine.hasDifferentLightProperties(air.defaultBlockState(),s))
                        throw new AssertionError("plant requires light check "+s);
        }
        boolean pileActive=vineActive && args[1].contains("_pile_");
        boolean jigsawWood=vineActive && args[1].contains("_jigsaw_");
        boolean jigsawWet=jigsawWood && args[1].contains("_jigsaw_wet_");
        boolean jigsawFence=jigsawWood && args[1].endsWith("_fence");
        boolean jigsawGate=jigsawWood && args[1].endsWith("_gate");
        boolean jigsawDoor=jigsawWood && args[1].endsWith("_door");
        boolean jigsawTrapdoor=jigsawWood && args[1].endsWith("_trapdoor");
        boolean jigsawBed=jigsawWood && args[1].endsWith("_bed");
        boolean jigsawTerracotta=jigsawWood && args[1].endsWith("_terracotta");
        boolean jigsawConcrete=jigsawWood && args[1].endsWith("_concrete");
        boolean jigsawPolishedStone=jigsawWood && args[1].endsWith("_polishedstone");
        boolean jigsawTorch=jigsawWood && (args[1].endsWith("_torch") || args[1].endsWith("_walltorch"));
        boolean jigsawGlass=jigsawWood && (args[1].endsWith("_glass") || args[1].endsWith("_pane"));
        boolean jigsawLantern=jigsawWood && args[1].endsWith("_lantern");
        boolean jigsawCandle=jigsawWood && args[1].endsWith("_candle");
        boolean jigsawBulb=jigsawWood && args[1].endsWith("_bulb");
        boolean jigsawCopper=jigsawWood && args[1].endsWith("_copperblock");
        boolean jigsawGrate=jigsawWood && args[1].endsWith("_grate");
        boolean jigsawTuff=jigsawWood && args[1].endsWith("_tuffblock");
        boolean jigsawLiquid=jigsawWood && (args[1].endsWith("_liquidwater") || args[1].endsWith("_liquidlava"));
        boolean jigsawVault=jigsawWood && args[1].endsWith("_vault");
        boolean jigsawTrialSpawner=jigsawWood && args[1].endsWith("_trialspawner");
        boolean jigsawCobweb=jigsawWood && args[1].endsWith("_cobweb");
        boolean jigsawChain=jigsawWood && args[1].endsWith("_chain");
        boolean jigsawSpeleothem=jigsawWood && (args[1].endsWith("_dripstone") || args[1].endsWith("_sulfurspike"));
        if(jigsawSpeleothem) for(var block:List.of(Blocks.POINTED_DRIPSTONE,Blocks.SULFUR_SPIKE))
            for(var state:block.getStateDefinition().getPossibleStates())
                if(state.hasBlockEntity() || state.getPostProcessPos(net.minecraft.world.level.EmptyBlockGetter.INSTANCE,BlockPos.ZERO)!=null || state.isCollisionShapeFullBlock(net.minecraft.world.level.EmptyBlockGetter.INSTANCE,BlockPos.ZERO))
                    throw new AssertionError("unsupported speleothem state "+state);
        boolean jigsawPot=jigsawWood && (args[1].endsWith("_flowerpot") || args[1].endsWith("_pottedbush"));
        boolean jigsawDecoratedPot=jigsawWood && args[1].endsWith("_decoratedpot");
        boolean jigsawBarrel=jigsawWood && args[1].endsWith("_barrel");
        boolean jigsawHopper=jigsawWood && args[1].endsWith("_hopper");
        boolean jigsawDispenser=jigsawWood && args[1].endsWith("_dispenser");
        boolean jigsawCarpet=jigsawWood && args[1].endsWith("_carpet");
        boolean jigsawLadder=jigsawWood && args[1].endsWith("_ladder");
        boolean jigsawButton=jigsawWood && args[1].endsWith("_button");
        boolean jigsawPressurePlate=jigsawWood && args[1].endsWith("_pressureplate");
        boolean jigsawTripwire=jigsawWood && args[1].endsWith("_tripwire");
        boolean jigsawTripwireHook=jigsawWood && args[1].endsWith("_tripwirehook");
        boolean jigsawStone=(jigsawCarpet || jigsawLadder || jigsawButton || jigsawPressurePlate || jigsawTripwire || jigsawTripwireHook) && args[1].contains("_jigsaw_stone_");
        boolean jigsawWater=(jigsawGate || jigsawDoor || jigsawBed || jigsawTerracotta || jigsawConcrete || jigsawPolishedStone || jigsawTorch || jigsawGlass || jigsawCarpet || jigsawBulb || jigsawCopper || jigsawTuff || jigsawPot) && args[1].contains("_jigsaw_water_");
        boolean patchActive=vineActive && args[1].endsWith("_patch_water");
        boolean patchVine=vineActive && (args[1].endsWith("_patch_vine_clay") || args[1].endsWith("_patch_vine_moss"));
        if(patchVine) for(var block:List.of(Blocks.CAVE_VINES,Blocks.CAVE_VINES_PLANT))
            for(var source:block.getStateDefinition().getPossibleStates())for(var target:List.of(Blocks.CLAY,Blocks.MOSS_BLOCK))
                if(source.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(source) || source.getPostProcessPos(null,BlockPos.ZERO)!=null || !source.getFluidState().isEmpty() || !LightEngine.hasDifferentLightProperties(source,target.defaultBlockState()))
                    throw new AssertionError("unsupported patch vine source "+source+" -> "+target);
        boolean magmaActive=vineActive && args[1].endsWith("_magma_block");
        boolean portalActive=vineActive && args[1].contains("_portal_");
        String portalSource=null, portalTarget=null;
        if(portalActive) {
            var spec=args[1].substring(args[1].indexOf("_portal_")+8).replaceFirst("^template_","").split("_to_",2);
            portalSource=spec[0].equals("magma") ? "magma_block" : spec[0];
            portalTarget=spec[1];
            var source=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+portalSource)).defaultBlockState();
            var target=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+portalTarget)).defaultBlockState();
            if(source.hasBlockEntity() || target.hasBlockEntity() || source.getLightDampening()!=15 || target.getLightDampening()!=15 || source.useShapeForLightOcclusion() || target.useShapeForLightOcclusion() || !LightEngine.hasDifferentLightProperties(source,target))throw new AssertionError("unsupported portal light change");
        }
        if(magmaActive) for(var name:List.of("coal_ore","deepslate_coal_ore","iron_ore","deepslate_iron_ore","copper_ore","deepslate_copper_ore","raw_iron_block","raw_copper_block","gold_ore","deepslate_gold_ore","redstone_ore","deepslate_redstone_ore","emerald_ore","deepslate_emerald_ore","lapis_ore","deepslate_lapis_ore","diamond_ore","deepslate_diamond_ore","nether_gold_ore","nether_quartz_ore","sulfur","cinnabar","deepslate","granite","diorite","andesite","tuff","calcite","gravel","sand","red_sand")) {
            var block=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name));
            for(var state:block.getStateDefinition().getPossibleStates())
                if(!state.isSolid() || !state.canOcclude() || state.hasBlockEntity() || !state.getFluidState().isEmpty() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(state) || state.getPostProcessPos(null,BlockPos.ZERO)!=null || !LightEngine.hasDifferentLightProperties(state,Blocks.MAGMA_BLOCK.defaultBlockState()))
                    throw new AssertionError("unsupported magma ore source "+state);
        }
        if(magmaActive) for(var name:List.of("stone","cinnabar","sulfur","deepslate","netherrack","basalt","blackstone","ancient_debris","dirt","grass_block","mud","clay","sand","sandstone","gravel","packed_ice","snow_block","podzol","coarse_dirt","rooted_dirt","mycelium","tuff","calcite","smooth_basalt","amethyst_block","budding_amethyst","granite","diorite","andesite","bedrock","red_sand","moss_block")) {
            var block=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name));
            for(var state:block.getStateDefinition().getPossibleStates())
                if(!state.isSolid() || !state.canOcclude() || state.hasBlockEntity() || !state.getFluidState().isEmpty() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(state) || state.getPostProcessPos(null,BlockPos.ZERO)!=null || state.getLightDampening()!=15 || state.getLightEmission()!=0 || state.useShapeForLightOcclusion() || LightEngine.hasDifferentLightProperties(state,Blocks.STONE.defaultBlockState()) || !LightEngine.hasDifferentLightProperties(state,Blocks.MAGMA_BLOCK.defaultBlockState()))
                    throw new AssertionError("unsupported magma opaque source "+state);
        }
        boolean lichenActive=vineActive && args[1].endsWith("_lichen");
        boolean dryLichen=lichenActive && args[1].contains("_dry_lichen");
        boolean lakeActive=vineActive && args[1].contains("_lake_");
        boolean lakeMixed=lakeActive && args[1].endsWith("_mixed");
        boolean lakeOre=lakeActive && args[1].contains("_iron_ore_");
        boolean lakeGenerated=lakeActive && args[1].contains("_lake_genore_");
        boolean lakeSpeleothem=lakeActive && (args[1].contains("_lake_spike_") || args[1].contains("_lake_dripstone_"));
        if(lakeSpeleothem) for(var block:List.of(Blocks.SULFUR_SPIKE,Blocks.POINTED_DRIPSTONE))
            for(var source:block.getStateDefinition().getPossibleStates()) {
                var wet=source.getValue(net.minecraft.world.level.block.SpeleothemBlock.WATERLOGGED);
                var fluid=source.getFluidState();
                if(source.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(source) || source.getPostProcessPos(null,BlockPos.ZERO)!=null || (wet ? !fluid.isSource() || fluid.getType()!=net.minecraft.world.level.material.Fluids.WATER : !fluid.isEmpty()) || LightEngine.hasDifferentLightProperties(source,Blocks.CAVE_AIR.defaultBlockState())!=wet || LightEngine.hasDifferentLightProperties(source,Blocks.WATER.defaultBlockState())==wet || LightEngine.hasDifferentLightProperties(source,Blocks.ICE.defaultBlockState())==wet || !LightEngine.hasDifferentLightProperties(source,Blocks.SULFUR.defaultBlockState()) || !LightEngine.hasDifferentLightProperties(source,Blocks.LAVA.defaultBlockState()))
                    throw new AssertionError("unsupported lake speleothem source "+source);
            }
        if(lakeGenerated) for(var name:List.of("coal_ore","deepslate_coal_ore","iron_ore","deepslate_iron_ore","copper_ore","deepslate_copper_ore","raw_iron_block","raw_copper_block","gold_ore","deepslate_gold_ore","emerald_ore","deepslate_emerald_ore","lapis_ore","deepslate_lapis_ore","diamond_ore","deepslate_diamond_ore","nether_gold_ore","nether_quartz_ore")) {
            var source=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name)).defaultBlockState();
            if(!source.isSolid() || !source.canOcclude() || source.hasBlockEntity() || !source.getFluidState().isEmpty() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(source) || source.getPostProcessPos(null,BlockPos.ZERO)!=null || LightEngine.hasDifferentLightProperties(source,Blocks.STONE.defaultBlockState()))
                throw new AssertionError("unsupported lake ore source "+source);
        }
        boolean vineActiveEmpty=vineActive && args[1].contains("_empty_");
        boolean vineActiveMany=vineActive && (args[1].equals("vine_active_many") || args[1].equals("vine_active_self_many"));
        boolean vineActiveTransition=vineActive && args[1].endsWith("_plain_then_glowing");
        boolean stagedActivate=args.length>1 && args[1].equals("tree_empty_full_activate");
        boolean replaceLeaf=args.length>1 && args[1].startsWith("log_active_sparse_replace_");
        boolean replaceLeafFresh=args.length>1 && args[1].equals("tree_fresh_replace_dark_log");
        boolean replaceLeafSelf=replaceLeaf && args[1].endsWith("_self_wide");
        boolean replaceLeafFar=replaceLeaf && args[1].endsWith("_far_wide");
        boolean activeEmptyWide=args.length>1 && (args[1].equals("tree_empty_active_wide") || args[1].equals("tree_empty_birch_leaf_self_wide") || replaceLeafSelf);
        boolean emptyFullWide=args.length>1 && (args[1].equals("tree_empty_full_wide") || args[1].equals("tree_empty_birch_leaf_wide") || args[1].equals("tree_empty_birch_log_wide") || stagedActivate || activeEmptyWide);
        boolean registerAfter=args.length>1 && args[1].startsWith("tree_empty_partial_register");
        w.emptyWest=registerAfter && args[1].endsWith("_empty");
        boolean emptyPartialWide=args.length>1 && (args[1].equals("tree_empty_partial_wide") || registerAfter);
        boolean skyWide=skyShadow || skyDark || emptyFullWide || emptyPartialWide || replaceLeaf || (args.length>1 && (args[1].equals("log_active_sparse_wide") || args[1].equals("log_active_sparse_litter_wide") || args[1].equals("log_active_sparse_birch_leaf_wide") || args[1].equals("log_active_sparse_birch_log_wide")));
        boolean treeSparse=args.length>1 && (args[1].startsWith("log_active_sparse") || skyShadow || skyDark);
        boolean treeEmptyFull=args.length>1 && (args[1].equals("tree_empty_full") || emptyFullWide || emptyPartialWide);
        boolean treeFreshEmpty=args.length>1 && args[1].equals("tree_fresh_empty");
        boolean emptyLeaf=args.length>1 && args[1].equals("tree_empty_leaf_active");
        boolean treeEmpty=args.length>1 && (args[1].equals("tree_empty") || emptyLeaf || noSky || treeEmptyFull || treeFreshEmpty || pileFreshEmpty);
        w.emptyEast=treeEmpty || treeSparse || vineActiveEmpty;
        w.sparseEast=treeSparse;
        w.sparseColumn=args.length>1 && args[1].equals("log_active_sparse_column");
        w.sparseShadow=skyShadow;
        w.sparseMany=skyMany;
        boolean logActive=args.length>1 && (args[1].equals("log_active_full") || args[1].equals("log_active_oak_full"));
        logActive |= args.length>1 && (args[1].equals("log_active_dirt_full") || args[1].equals("log_active_rooted_dirt_full"));
        boolean leafFull=args.length>1 && (args[1].equals("leaf_active_full") || args[1].equals("leaf_active_oak_full") || leafMany || logActive || treeEmptyFull || treeSparse || treeFreshEmpty || pileFreshEmpty);
        boolean leafActive=args.length>1 && (args[1].equals("leaf_active") || leafFull || treeEmpty);
        boolean normal=args.length>1 && args[1].equals("normal");
        boolean queued=args.length>1 && (args[1].equals("magma_queued") || args[1].equals("magma_exposed_queued") || args[1].equals("vine_queued") || args[1].equals("vine_plain_queued") || args[1].equals("vine_existing_queued") || args[1].equals("vine_full_queued"));
        boolean magma=args.length>1 && (args[1].equals("magma") || args[1].equals("magma_queued") || args[1].equals("magma_exposed") || args[1].equals("magma_exposed_queued"));
        boolean exposed=args.length>1 && args[1].startsWith("magma_exposed");
        boolean vine=args.length>1 && (vineActive || args[1].equals("vine") || args[1].equals("vine_queued") || args[1].equals("vine_plain") || args[1].equals("vine_plain_queued") || args[1].equals("vine_existing") || args[1].equals("vine_existing_queued") || args[1].equals("vine_full") || args[1].equals("vine_full_queued"));
        boolean full=args.length>1 && args[1].startsWith("vine_full");
        w.wide=full || blockCase || skyActivate || stagedActivate || activeEmptyWide || vineSelf || pileFresh;
        boolean plain=args.length>1 && (args[1].startsWith("vine_plain") || (vineActive && args[1].endsWith("_plain")));
        boolean existing=args.length>1 && (args[1].startsWith("vine_existing") || args[1].equals("vine_active_existing") || args[1].equals("vine_active_self_existing"));
        w.magmaOnly=magma || magmaActive;
        w.portalSources=portalActive;
        boolean partial=args.length>1 && (args[1].equals("partial") || ore || normal || magma || (vine && !vineActive) || emptyPartialWide || (leafActive && !leafFull));
        boolean equivalent=args.length>1 && args[1].equals("equivalent");
        boolean late=args.length>1 && args[1].startsWith("late");
        boolean lateMulti=args.length>1 && args[1].equals("late_multi");
        w.lateFar=args.length>1 && args[1].equals("late_far");
        w.mixed=args.length>1 && (args[1].equals("mixed") || equivalent || late);
        int radius=(w.mixed || w.wide)?2:1;
        FakeChunk eastSection=null, westSection=null, farSection=null, centerSection=null;
        for(int z=-radius;z<=radius;z++) for(int x=-radius;x<=radius;x++){
            var chunk=w.new TestChunk(x,z); w.chunks.put(new ChunkPos(x,z),chunk);
            var fake=(FakeChunk)unsafe.allocateInstance(FakeChunk.class);
            var container=new PalettedContainer<>(Blocks.AIR.defaultBlockState(),Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY));
            fake.section=new LevelChunkSection(container,null);
            if(x==1 && z==0) eastSection=fake;
            if(x==0 && z==0) centerSection=fake;
            if(x==-1 && z==0) westSection=fake;
            if(x==2 && z==0) farSection=fake;
            if(!w.isolated && !((treeEmpty || treeSparse || vineActiveEmpty) && x==1 && z==0) && !(w.emptyWest && x==-1 && z==0)) for(int y=0;y<8;y++) for(int lz=0;lz<16;lz++) for(int lx=0;lx<16;lx++) fake.section.setBlockState(lx,y,lz,Blocks.STONE.defaultBlockState());
            if(w.isolated && x==0 && z==0)fake.section.setBlockState(0,0,0,Blocks.STONE.defaultBlockState());
            if(treeSparse && x==1 && z==0) fake.section.setBlockState(w.sparseColumn || skyShadow?0:15,skyShadow?11:0,w.sparseColumn || skyShadow?8:0,Blocks.STONE.defaultBlockState());
            if(args.length>1 && args[1].equals("log_active_sparse_litter_wide") && x==1 && z==0) {
                var pos=new BlockPos(16,10,8); var litter=Blocks.LEAF_LITTER.defaultBlockState();
                fake.section.setBlockState(0,10,8,litter); w.edits.put(pos,litter);
            }
            if((replaceLeaf || replaceLeafFresh) && x==1 && z==0) {
                var leaves=args[1].contains("_replace_oak_") ? Blocks.OAK_LEAVES
                    : args[1].contains("_replace_azalea_") ? Blocks.AZALEA_LEAVES : Blocks.DARK_OAK_LEAVES;
                var source=leaves.defaultBlockState()
                    .setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.DISTANCE,3)
                    .setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.PERSISTENT,false)
                    .setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,false);
                fake.section.setBlockState(0,10,8,source); w.edits.put(new BlockPos(16,10,8),source);
            }
            if(skyMany && x==1 && z==0){ fake.section.setBlockState(0,11,9,Blocks.STONE.defaultBlockState()); fake.section.setBlockState(1,11,8,Blocks.STONE.defaultBlockState()); }
            if(x==1 && z==0 && !blockCase && !magma && !magmaActive && !portalActive && !treeEmpty && !treeSparse && !vineActiveEmpty) fake.section.setBlockState(1,10,8,Blocks.TORCH.defaultBlockState());
            if(x==1 && z==0 && lichenActive && !dryLichen) {
                var water=Blocks.WATER.defaultBlockState();
                fake.section.setBlockState(0,10,8,water); w.edits.put(new BlockPos(16,10,8),water);
            }
            if(x==1 && z==0 && kelpColumn) {
                var water=Blocks.WATER.defaultBlockState();
                fake.section.setBlockState(0,10,8,water); w.edits.put(new BlockPos(16,10,8),water);
            }
            if(x==1 && z==0 && (roomActive || geodeActive || mineshaftActive)) {
                var marker=geodeActive ? "_geode_" : mineshaftActive ? "_mineshaft_" : "_room_";
                var name=args[1].substring(args[1].indexOf(marker)+marker.length());
                if(roomReadd)name=name.substring(0,name.length()-5);
                name=(geodeActive || mineshaftActive) ? name.split("_to_",2)[0] : name.substring(0,name.length()-4);
                boolean geodeLichen=geodeActive && (name.equals("glow_lichen_dry") || name.equals("glow_lichen_wet"));
                boolean geodeLichenWet=geodeLichen && name.endsWith("_wet");
                boolean geodeCrystalWet=geodeActive && name.startsWith("wet_");
                if(geodeCrystalWet)name=name.substring("wet_".length());
                boolean geodeCrystal=geodeActive && (name.endsWith("_amethyst_bud") || name.equals("amethyst_cluster"));
                if(geodeCrystalWet && !geodeCrystal)throw new AssertionError("invalid wet crystal mode");
                if(geodeLichen)name="glow_lichen";
                var axis=name.startsWith("deepslate_") ? name.substring("deepslate_".length()) : "";
                var block=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+(axis.isEmpty()?name:"deepslate")));
                var source=block.defaultBlockState();
                if(!axis.isEmpty())source=source.setValue(net.minecraft.world.level.block.RotatedPillarBlock.AXIS,Direction.Axis.byName(axis));
                if(name.equals("redstone_ore"))source=source.setValue(net.minecraft.world.level.block.RedStoneOreBlock.LIT,true);
                if(name.equals("oak_fence"))source=source.setValue(net.minecraft.world.level.block.FenceBlock.NORTH,true);
                if(geodeLichen)source=source.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.NORTH,true).setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,geodeLichenWet);
                if(geodeCrystal)source=source.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.FACING,Direction.UP).setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,geodeCrystalWet);
                var target=geodeActive ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+args[1].split("_to_",2)[1])).defaultBlockState() : Blocks.CAVE_AIR.defaultBlockState();
                if(geodeCrystal)
                    for(var crystal:block.getStateDefinition().getPossibleStates()) {
                        var wet=crystal.getValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED);
                        var fluid=crystal.getFluidState();
                        if(wet==geodeCrystalWet && (crystal.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(crystal) || crystal.getPostProcessPos(null,BlockPos.ZERO)!=null || (wet ? !fluid.isSource() || fluid.getType()!=net.minecraft.world.level.material.Fluids.WATER : !fluid.isEmpty()) || !LightEngine.hasDifferentLightProperties(crystal,target)))throw new AssertionError("unsupported geode crystal source "+crystal+" -> "+target);
                    }
                if(geodeLichen)
                    for(var lichen:block.getStateDefinition().getPossibleStates()) {
                        var fluid=lichen.getFluidState();
                        var wet=lichen.getValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED);
                        if(lichen.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(lichen) || lichen.getPostProcessPos(null,BlockPos.ZERO)!=null || (wet ? !fluid.isSource() || fluid.getType()!=net.minecraft.world.level.material.Fluids.WATER : !fluid.isEmpty()))throw new AssertionError("unsupported geode lichen source "+lichen);
                    }
                if(geodeActive && (name.equals("water") || name.equals("lava")))
                    for(var fluid:block.getStateDefinition().getPossibleStates())
                        if(fluid.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(fluid) || fluid.getPostProcessPos(null,BlockPos.ZERO)!=null || !LightEngine.hasDifferentLightProperties(fluid,target))throw new AssertionError("unsupported geode fluid source "+fluid+" -> "+target);
                if(source.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(source) || source.getPostProcessPos(null,BlockPos.ZERO)!=null || (mineshaftActive && !source.getFluidState().isEmpty()) || (!source.isSolid() && !source.isAir() && !(geodeActive && (name.equals("oak_fence") || name.equals("water") || name.equals("lava") || geodeLichen || geodeCrystal)) && !mineshaftActive) || !LightEngine.hasDifferentLightProperties(source,target))throw new AssertionError("invalid room source "+source);
                fake.section.setBlockState(0,10,8,source);w.edits.put(new BlockPos(16,10,8),source);
            }
            if(x==1 && z==0 && (jigsawWet || jigsawWater)) {
                var water=Blocks.WATER.defaultBlockState();
                fake.section.setBlockState(0,10,8,water); w.edits.put(new BlockPos(16,10,8),water);
            }
            if(x==1 && z==0 && jigsawStone) {
                var stone=Blocks.STONE.defaultBlockState();
                fake.section.setBlockState(0,10,8,stone); w.edits.put(new BlockPos(16,10,8),stone);
            }
            if(x==1 && z==0 && patchActive) {
                var clay=Blocks.CLAY.defaultBlockState();
                fake.section.setBlockState(0,10,8,clay); w.edits.put(new BlockPos(16,10,8),clay);
            }
            if(x==1 && z==0 && patchVine) {
                var source=(args[1].contains("_head_") ? Blocks.CAVE_VINES : Blocks.CAVE_VINES_PLANT).defaultBlockState().setValue(net.minecraft.world.level.block.CaveVines.BERRIES,args[1].contains("_glow_"));
                if(args[1].contains("_head_"))source=source.setValue(net.minecraft.world.level.block.GrowingPlantHeadBlock.AGE,7);
                fake.section.setBlockState(0,10,8,source);w.edits.put(new BlockPos(16,10,8),source);
            }
            if(x==1 && z==0 && lakeActive) {
                int[][] positions=lakeMixed ? new int[][]{{16,10,8},{16,10,9},{16,9,8}} : new int[][]{{16,10,8}};
                var axis=args[1].contains("_deepslate_x_") ? Direction.Axis.X : args[1].contains("_deepslate_z_") ? Direction.Axis.Z : Direction.Axis.Y;
                var oreName=lakeGenerated ? args[1].split("_lake_genore_",2)[1].replaceFirst("_[^_]+$", "") : "stone";
                var stone=lakeSpeleothem ? (args[1].contains("_lake_spike_") ? Blocks.SULFUR_SPIKE : Blocks.POINTED_DRIPSTONE).defaultBlockState().setValue(net.minecraft.world.level.block.SpeleothemBlock.TIP_DIRECTION,Direction.UP).setValue(net.minecraft.world.level.block.SpeleothemBlock.THICKNESS,net.minecraft.world.level.block.state.properties.SpeleothemThickness.TIP).setValue(net.minecraft.world.level.block.SpeleothemBlock.WATERLOGGED,args[1].contains("_wet_"))
                    : lakeGenerated ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+oreName)).defaultBlockState()
                    : args[1].contains("_redstone_ore_")
                    ? (args[1].contains("_deepslate_redstone_ore_") ? Blocks.DEEPSLATE_REDSTONE_ORE : Blocks.REDSTONE_ORE).defaultBlockState().setValue(net.minecraft.world.level.block.RedStoneOreBlock.LIT,args[1].contains("_lit_"))
                    : lakeOre ? Blocks.DEEPSLATE_IRON_ORE.defaultBlockState()
                    : args[1].contains("_cinnabar_") ? Blocks.CINNABAR.defaultBlockState()
                    : args[1].contains("_sulfur_") ? Blocks.SULFUR.defaultBlockState()
                    : args[1].contains("_granite_") ? Blocks.GRANITE.defaultBlockState()
                    : args[1].contains("_diorite_") ? Blocks.DIORITE.defaultBlockState()
                    : args[1].contains("_andesite_") ? Blocks.ANDESITE.defaultBlockState()
                    : args[1].contains("_tuff_") ? Blocks.TUFF.defaultBlockState()
                    : args[1].contains("_calcite_") ? Blocks.CALCITE.defaultBlockState()
                    : args[1].contains("_deepslate_") ? Blocks.DEEPSLATE.defaultBlockState().setValue(net.minecraft.world.level.block.RotatedPillarBlock.AXIS,axis)
                    : Blocks.STONE.defaultBlockState();
                if((lakeOre || args[1].contains("_redstone_ore_")) && (stone.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(stone) || stone.getPostProcessPos(null,BlockPos.ZERO)!=null || !stone.isSolid())) throw new AssertionError("unsupported lake ore effects");
                for(var p:positions){ var pos=new BlockPos(p[0],p[1],p[2]);
                    fake.section.setBlockState(p[0]-16,p[1],p[2],stone); w.edits.put(pos,stone); }
            }
            if(x==1 && z==0 && patchFreshWater) {
                fake.section.setBlockState(0,10,8,Blocks.CLAY.defaultBlockState());
                w.edits.put(new BlockPos(16,10,8),Blocks.CLAY.defaultBlockState());
            }
            if(x==1 && z==0 && (freshWaterDripleaf || freshDripleafSequence)) {
                fake.section.setBlockState(0,10,8,Blocks.WATER.defaultBlockState());
                w.edits.put(new BlockPos(16,10,8),Blocks.WATER.defaultBlockState());
            }
            if(x==1 && z==0 && freshWaterlogDripleaf) {
                var initial=Blocks.BIG_DRIPLEAF.defaultBlockState().setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_FACING,net.minecraft.core.Direction.NORTH).setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,false);
                fake.section.setBlockState(0,10,8,initial);
                w.edits.put(new BlockPos(16,10,8),initial);
            }
            if(blockCase && x==0 && z==0){
                fake.section.setBlockState(12,10,8,Blocks.TORCH.defaultBlockState()); fake.section.setBlockState(14,10,8,Blocks.TORCH.defaultBlockState());
                if(w.stairSky){
                    for(int lx=11;lx<=15;lx++) for(int y=9;y<=11;y++) for(int lz=7;lz<=9;lz++) {
                        var p=new BlockPos(lx,y,lz);
                        var block=((y==10 && lz==8) || (lx==12 && y==11 && lz==8))?Blocks.AIR.defaultBlockState():Blocks.STONE.defaultBlockState();
                        fake.section.setBlockState(lx,y,lz,block);w.edits.put(p,block);
                    }
                    var stair=Blocks.OAK_STAIRS.defaultBlockState();
                    fake.section.setBlockState(13,10,8,stair);w.edits.put(new BlockPos(13,10,8),stair);
                    var neighbor=stair.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_FACING,Direction.SOUTH);
                    fake.section.setBlockState(14,10,8,neighbor);w.edits.put(new BlockPos(14,10,8),neighbor);
                } else if(w.stairCase){
                    for(int lx=11;lx<=15;lx++) for(int y=9;y<=11;y++) for(int lz=7;lz<=9;lz++) {
                        var p=new BlockPos(lx,y,lz);
                        var block=(y==10 && lz==8)?Blocks.AIR.defaultBlockState():Blocks.STONE.defaultBlockState();
                        fake.section.setBlockState(lx,y,lz,block);w.edits.put(p,block);
                    }
                    fake.section.setBlockState(12,10,8,Blocks.TORCH.defaultBlockState());w.edits.put(new BlockPos(12,10,8),Blocks.TORCH.defaultBlockState());
                    var stair=Blocks.OAK_STAIRS.defaultBlockState();
                    fake.section.setBlockState(13,10,8,stair);
                    w.edits.put(new BlockPos(13,10,8),stair);
                    var neighbor=stair.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_FACING,Direction.SOUTH);
                    fake.section.setBlockState(14,10,8,neighbor);w.edits.put(new BlockPos(14,10,8),neighbor);
                }
            }
            if(x==1 && z==0 && w.lateFar) fake.section.setBlockState(15,10,8,Blocks.TORCH.defaultBlockState());
            if(x==1 && z==0 && existing){
                var initial=Blocks.CAVE_VINES_PLANT.defaultBlockState().setValue(net.minecraft.world.level.block.CaveVines.BERRIES,false);
                fake.section.setBlockState(0,10,8,initial);
                w.edits.put(new BlockPos(16,10,8),initial);
            }
            if(x==1 && z==0 && magma) fake.section.setBlockState(0,8,8,Blocks.WATER.defaultBlockState());
            if(x==1 && z==0 && magmaActive) {
                fake.section.setBlockState(0,8,8,Blocks.WATER.defaultBlockState());
                if(args[1].contains("_raw_iron_block_") || args[1].contains("_raw_copper_block_")) {
                    var source=(args[1].contains("_raw_iron_block_") ? Blocks.RAW_IRON_BLOCK : Blocks.RAW_COPPER_BLOCK).defaultBlockState();
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                } else if(args[1].contains("_coal_ore_")) {
                    var source=args[1].contains("_deepslate_coal_ore_") ? Blocks.DEEPSLATE_COAL_ORE.defaultBlockState() : Blocks.COAL_ORE.defaultBlockState();
                    if(source.hasBlockEntity() || net.minecraft.world.entity.ai.village.poi.PoiTypes.hasPoi(source) || source.getPostProcessPos(null,BlockPos.ZERO)!=null || !source.isSolid())throw new AssertionError("unsupported magma source effects");
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                } else if(args[1].contains("_potent_sulfur_")) {
                    var source=Blocks.POTENT_SULFUR.defaultBlockState();
                    if(!source.hasBlockEntity() || !LightEngine.hasDifferentLightProperties(source,Blocks.MAGMA_BLOCK.defaultBlockState()))throw new AssertionError("invalid potent sulfur source");
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                } else if(args[1].contains("_deepslate_x_") || args[1].contains("_deepslate_y_") || args[1].contains("_deepslate_z_")) {
                    var axis=args[1].contains("_deepslate_x_") ? Direction.Axis.X : args[1].contains("_deepslate_z_") ? Direction.Axis.Z : Direction.Axis.Y;
                    var source=Blocks.DEEPSLATE.defaultBlockState().setValue(net.minecraft.world.level.block.RotatedPillarBlock.AXIS,axis);
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                } else if(Arrays.stream(new String[]{"sulfur","cinnabar","granite","diorite","andesite","tuff","calcite","gravel","red_sand","sand","dirt","clay","mud","packed_ice"}).anyMatch(name->args[1].contains("_"+name+"_"))) {
                    var name=Arrays.stream(new String[]{"sulfur","cinnabar","granite","diorite","andesite","tuff","calcite","gravel","red_sand","sand","dirt","clay","mud","packed_ice"}).filter(n->args[1].contains("_"+n+"_")).findFirst().orElseThrow();
                    var source=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name)).defaultBlockState();
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                } else if(args[1].contains("_redstone_ore_")) {
                    var source=(args[1].contains("_deepslate_redstone_ore_") ? Blocks.DEEPSLATE_REDSTONE_ORE : Blocks.REDSTONE_ORE).defaultBlockState().setValue(net.minecraft.world.level.block.RedStoneOreBlock.LIT,true);
                    fake.section.setBlockState(0,7,8,source); w.edits.put(new BlockPos(16,7,8),source);
                }
            }
            if(x==1 && z==0 && portalActive) {
                var source=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+portalSource)).defaultBlockState();
                fake.section.setBlockState(0,10,8,source); w.edits.put(new BlockPos(16,10,8),source);
            }
            if(x==1 && z==0 && exposed) { fake.section.setBlockState(1,7,8,Blocks.AIR.defaultBlockState()); w.edits.put(new BlockPos(17,7,8),Blocks.AIR.defaultBlockState()); }
            if(w.mixed && x==0 && z==0) fake.section.setBlockState(0,10,8,Blocks.TORCH.defaultBlockState());
            if((!partial && !w.mixed) || (x==1 && z==0 && !late) || ((w.mixed || emptyPartialWide) && x==0 && z==0)){
                chunk.sources.fillFrom(fake);
                engine.updateSectionStatus(SectionPos.of(x,0,z),fake.section.hasOnlyAir());
            }
        }
        drain(engine); var stages=new JsonArray();
        if(args.length>1 && (args[1].startsWith("tree_fresh_") || pileFresh || patchFreshWater || freshWaterDripleaf || freshWaterlogDripleaf || freshDripleafSequence)){
            var before=new JsonArray(); before.add(capture(engine,0)); before.add(capture(engine,1)); stages.add(before);
            var pile=args[1].endsWith("_snow") ? Blocks.SNOW : args[1].endsWith("_hay") ? Blocks.HAY_BLOCK : args[1].endsWith("_ice") ? Blocks.BLUE_ICE : Blocks.JACK_O_LANTERN;
            var state=pileFresh ? pile.defaultBlockState() : (freshWaterDripleaf || freshWaterlogDripleaf || freshDripleafSequence) ? Blocks.BIG_DRIPLEAF.defaultBlockState().setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_FACING,net.minecraft.core.Direction.NORTH).setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,freshWaterlogDripleaf) : patchFreshWater ? Blocks.WATER.defaultBlockState() : args[1].equals("tree_fresh_birch_log") ? Blocks.BIRCH_LOG.defaultBlockState() : args[1].equals("tree_fresh_birch_leaf") ? Blocks.BIRCH_LEAVES.defaultBlockState() : args[1].equals("tree_fresh_oak_log") ? Blocks.OAK_LOG.defaultBlockState() : args[1].equals("tree_fresh_oak_leaf") ? Blocks.OAK_LEAVES.defaultBlockState() : (args[1].equals("tree_fresh_log") || treeFreshEmpty || replaceLeafFresh) ? Blocks.DARK_OAK_LOG.defaultBlockState() : Blocks.DARK_OAK_LEAVES.defaultBlockState();
            if(args[1].equals("tree_fresh_dirt"))state=Blocks.DIRT.defaultBlockState();
            if(args[1].equals("tree_fresh_rooted_dirt"))state=Blocks.ROOTED_DIRT.defaultBlockState();
            var pos=new BlockPos(16,10,8);
            boolean wasEmpty=eastSection.section.hasOnlyAir();
            var old=eastSection.section.setBlockState(0,10,8,state); w.edits.put(pos,state);
            if(wasEmpty!=eastSection.section.hasOnlyAir()) engine.updateSectionStatus(SectionPos.of(1,0,0),eastSection.section.hasOnlyAir());
            w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,10,8);
            if(!LightEngine.hasDifferentLightProperties(old,state))throw new AssertionError("missing tree light check");
            engine.checkBlock(pos);
            if(freshDripleafSequence) {
                var wet=state.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,true);
                var intermediate=eastSection.section.setBlockState(0,10,8,wet); w.edits.put(pos,wet);
                w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,10,8);
                if(!LightEngine.hasDifferentLightProperties(intermediate,wet))throw new AssertionError("missing waterlog light check");
                engine.checkBlock(pos);
            }
            drain(engine);
            var checked=new JsonArray(); checked.add(capture(engine,0)); checked.add(capture(engine,1)); stages.add(checked);
            engine.propagateLightSources(new ChunkPos(0,0)); drain(engine);
            var active=new JsonArray(); active.add(capture(engine,0)); active.add(capture(engine,1)); stages.add(active);
            if(pileFresh) {
                engine.propagateLightSources(new ChunkPos(1,0)); drain(engine);
                var eastActive=new JsonArray(); eastActive.add(capture(engine,0)); eastActive.add(capture(engine,1)); stages.add(eastActive);
            }
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(blockCase){
            engine.propagateLightSources(new ChunkPos(0,0)); drain(engine); stages.add(captureWide(engine));
            String mode=args[1];
            int[][] positions=mode.equals("block_incremental_activate_many") ? new int[][]{{16,10,8},{17,10,8},{30,10,4}} :
                mode.equals("block_incremental_many") ? new int[][]{{14,10,8},{15,10,8},{16,10,8}} :
                mode.startsWith("block_incremental_stair_") ? new int[][]{{13,10,8}} :
                mode.equals("block_incremental_remove") ? new int[][]{{14,10,8}} :
                mode.equals("block_incremental_obstruct") ? new int[][]{{15,10,8}} :
                mode.equals("block_incremental_add_active") ? new int[][]{{13,10,9}} : new int[][]{{16,10,8}};
            for(var p:positions){
                var pos=new BlockPos(p[0],p[1],p[2]); var fake=p[0]<16 ? centerSection : eastSection;
                BlockState state=mode.startsWith("block_incremental_stair_") ? Blocks.OAK_STAIRS.defaultBlockState().setValue(
                    net.minecraft.world.level.block.state.properties.BlockStateProperties.STAIRS_SHAPE,
                    (mode.endsWith("outer") || mode.endsWith("sequence")) ? net.minecraft.world.level.block.state.properties.StairsShape.OUTER_LEFT : net.minecraft.world.level.block.state.properties.StairsShape.INNER_RIGHT) :
                    (p[0]==14 && p[2]==8) ? Blocks.AIR.defaultBlockState() :
                    (p[0]==15 && p[2]==8) ? Blocks.STONE.defaultBlockState() : Blocks.TORCH.defaultBlockState();
                var old=fake.section.setBlockState(Math.floorMod(p[0],16),p[1],p[2],state); w.edits.put(pos,state);
                if(!LightEngine.hasDifferentLightProperties(old,state))throw new AssertionError("missing block light check");
                w.chunks.get(new ChunkPos(Math.floorDiv(p[0],16),0)).sources.update(fake,Math.floorMod(p[0],16),p[1],p[2]);
                engine.checkBlock(pos);
            }
            if(mode.equals("block_incremental_many"))engine.checkBlock(new BlockPos(14,10,8));
            stages.add(captureWide(engine)); drain(engine); stages.add(captureWide(engine));
            if(mode.equals("block_incremental_stair_sequence")){
                var pos=new BlockPos(13,10,8);
                var state=Blocks.OAK_STAIRS.defaultBlockState().setValue(
                    net.minecraft.world.level.block.state.properties.BlockStateProperties.STAIRS_SHAPE,
                    net.minecraft.world.level.block.state.properties.StairsShape.INNER_RIGHT);
                var old=centerSection.section.setBlockState(13,10,8,state);w.edits.put(pos,state);
                if(!LightEngine.hasDifferentLightProperties(old,state))throw new AssertionError("missing second stair light check");
                w.chunks.get(new ChunkPos(0,0)).sources.update(centerSection,13,10,8);
                engine.checkBlock(pos);stages.add(captureWide(engine));drain(engine);stages.add(captureWide(engine));
            }
            if(mode.startsWith("block_incremental_activate")){
                engine.propagateLightSources(new ChunkPos(1,0)); stages.add(captureWide(engine));
                drain(engine); stages.add(captureWide(engine));
            }
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(leafActive){
            engine.propagateLightSources(new ChunkPos(activeEmptyWide?1:replaceLeafFar?-1:leafFull?0:1,0)); drain(engine); stages.add(skyWide ? captureWide(engine) : capture(engine));
            var state=args[1].contains("birch_leaf") ? Blocks.BIRCH_LEAVES.defaultBlockState() : args[1].contains("birch_log") ? Blocks.BIRCH_LOG.defaultBlockState() : args[1].contains("oak_leaf") || args[1].equals("leaf_active_oak_full") ? Blocks.OAK_LEAVES.defaultBlockState() : args[1].contains("oak_log") || args[1].equals("log_active_oak_full") ? Blocks.OAK_LOG.defaultBlockState() : vineNoSky ? Blocks.CAVE_VINES_PLANT.defaultBlockState().setValue(net.minecraft.world.level.block.CaveVines.BERRIES,true) : emptyLeaf ? Blocks.DARK_OAK_LEAVES.defaultBlockState() : (logActive || treeEmpty || treeSparse) ? Blocks.DARK_OAK_LOG.defaultBlockState() : Blocks.DARK_OAK_LEAVES.defaultBlockState();
            if(replaceLeaf && args[1].contains("_to_birch_")) state=Blocks.BIRCH_LOG.defaultBlockState().setValue(net.minecraft.world.level.block.RotatedPillarBlock.AXIS,Direction.Axis.X);
            if(replaceLeaf && args[1].contains("_to_oak_")) state=Blocks.OAK_LOG.defaultBlockState().setValue(net.minecraft.world.level.block.RotatedPillarBlock.AXIS,Direction.Axis.Z);
            if(args[1].equals("log_active_dirt_full"))state=Blocks.DIRT.defaultBlockState();
            if(args[1].equals("log_active_rooted_dirt_full"))state=Blocks.ROOTED_DIRT.defaultBlockState();
            int[][] positions=skyMany ? new int[][]{{16,10,8},{16,10,9},{17,10,8}} : leafMany ? new int[][]{{16,10,8},{17,11,8},{31,10,4},{16,9,10}} : new int[][]{{16,10,8}};
            for(var p:positions){
                var pos=new BlockPos(p[0],p[1],p[2]); boolean wasEmpty=eastSection.section.hasOnlyAir();
                var old=eastSection.section.setBlockState(p[0]-16,p[1],p[2],state); w.edits.put(pos,state);
                if(wasEmpty!=eastSection.section.hasOnlyAir()) {
                    if(!treeEmpty)throw new AssertionError("unexpected section transition");
                    engine.updateSectionStatus(SectionPos.of(1,0,0),eastSection.section.hasOnlyAir());
                }
                w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,p[0]-16,p[1],p[2]);
                if(!LightEngine.hasDifferentLightProperties(old,state))throw new AssertionError("missing leaf light check");
                engine.checkBlock(pos);
            }
            if(skyMany)engine.checkBlock(new BlockPos(16,10,8));
            if(skyWide && args.length>2) Files.writeString(Path.of(args[2]),pendingSkyChecks(engine).toString());
            stages.add(skyWide ? captureWide(engine) : capture(engine)); drain(engine); stages.add(skyWide ? captureWide(engine) : capture(engine));
            if(stagedActivate){ engine.propagateLightSources(new ChunkPos(1,0)); stages.add(captureWide(engine)); drain(engine); stages.add(captureWide(engine)); }
            if(skyActivate){ engine.propagateLightSources(new ChunkPos(1,0)); stages.add(captureWide(engine)); drain(engine); stages.add(captureWide(engine)); }
            if(registerAfter){
                w.chunks.get(new ChunkPos(-1,0)).sources.fillFrom(westSection);
                engine.updateSectionStatus(SectionPos.of(-1,0,0),westSection.section.hasOnlyAir());
                stages.add(captureWide(engine)); drain(engine); stages.add(captureWide(engine));
            }
            if(args.length>1 && args[1].equals("log_active_sparse_twice")){
                var pos=new BlockPos(16,10,9);
                var old=eastSection.section.setBlockState(0,10,9,Blocks.DARK_OAK_LOG.defaultBlockState());
                w.edits.put(pos,Blocks.DARK_OAK_LOG.defaultBlockState());
                w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,10,9);
                if(!LightEngine.hasDifferentLightProperties(old,Blocks.DARK_OAK_LOG.defaultBlockState()))throw new AssertionError("missing second light check");
                engine.checkBlock(pos); stages.add(capture(engine)); drain(engine); stages.add(capture(engine));
            }
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(vineActive){
            engine.propagateLightSources(new ChunkPos(vineSelf?1:0,0)); drain(engine); stages.add(captureWide(engine));
            var allocation=new JsonArray();
            if(args.length>2 && (args[1].contains("_empty_room_") || args[1].contains("_empty_mineshaft_") || args[1].contains("_empty_geode_")))allocation.add(captureWideAllocation(engine));
            int[][] positions=magmaActive ? new int[][]{{16,7,8}} : lakeMixed ? new int[][]{{16,10,8},{16,10,9},{16,9,8}} : vineActiveTransition ? new int[][]{{16,10,8},{16,10,8}} : vineActiveMany ? new int[][]{{16,10,8},{16,9,8},{16,8,8}} : new int[][]{{16,10,8}};
            for(int i=0;i<positions.length;i++){
                var p=positions[i]; var pos=new BlockPos(p[0],p[1],p[2]);
                boolean berries=vineActiveTransition ? i==1 : vineActiveMany ? i!=1 : !plain;
                var block=args[1].equals("vine_active_head") ? Blocks.CAVE_VINES : Blocks.CAVE_VINES_PLANT;
                var pile=args[1].endsWith("_pile_snow") ? Blocks.SNOW : args[1].endsWith("_pile_hay") ? Blocks.HAY_BLOCK : args[1].endsWith("_pile_ice") ? Blocks.BLUE_ICE : args[1].endsWith("_pile_melon") ? Blocks.MELON : args[1].endsWith("_pile_pumpkin") ? Blocks.PUMPKIN : Blocks.JACK_O_LANTERN;
                var state=jigsawWood ? (args[1].endsWith("_log") ? Blocks.OAK_LOG.defaultBlockState() : args[1].endsWith("_slab") ? Blocks.OAK_SLAB.defaultBlockState() : args[1].endsWith("_stairs") ? (args[1].contains("_copper_") ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:waxed_oxidized_cut_copper_stairs")).defaultBlockState() : Blocks.OAK_STAIRS.defaultBlockState()) : jigsawFence ? Blocks.OAK_FENCE.defaultBlockState() : jigsawGate ? Blocks.OAK_FENCE_GATE.defaultBlockState() : jigsawDoor ? Blocks.OAK_DOOR.defaultBlockState() : jigsawTrapdoor ? (args[1].contains("_copper_") ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:waxed_oxidized_copper_trapdoor")).defaultBlockState() : Blocks.DARK_OAK_TRAPDOOR.defaultBlockState()) : jigsawTerracotta ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:white_terracotta")).defaultBlockState() : jigsawConcrete ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:red_concrete")).defaultBlockState() : jigsawPolishedStone ? Blocks.POLISHED_ANDESITE.defaultBlockState() : jigsawBed ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:white_bed")).defaultBlockState() : jigsawTorch ? (args[1].endsWith("_walltorch") ? Blocks.WALL_TORCH.defaultBlockState() : Blocks.TORCH.defaultBlockState()) : jigsawTripwire ? Blocks.TRIPWIRE.defaultBlockState() : jigsawTripwireHook ? Blocks.TRIPWIRE_HOOK.defaultBlockState() : jigsawPressurePlate ? Blocks.OAK_PRESSURE_PLATE.defaultBlockState() : jigsawButton ? Blocks.OAK_BUTTON.defaultBlockState() : jigsawLadder ? Blocks.LADDER.defaultBlockState() : jigsawCarpet ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:blue_carpet")).defaultBlockState() : jigsawDecoratedPot ? Blocks.DECORATED_POT.defaultBlockState() : jigsawBarrel ? Blocks.BARREL.defaultBlockState() : jigsawDispenser ? Blocks.DISPENSER.defaultBlockState() : jigsawHopper ? Blocks.HOPPER.defaultBlockState() : jigsawTrialSpawner ? Blocks.TRIAL_SPAWNER.defaultBlockState() : jigsawCobweb ? Blocks.COBWEB.defaultBlockState() : jigsawChain ? Blocks.IRON_CHAIN.defaultBlockState() : jigsawSpeleothem ? (args[1].endsWith("_dripstone") ? Blocks.POINTED_DRIPSTONE.defaultBlockState() : Blocks.SULFUR_SPIKE.defaultBlockState()) : jigsawPot ? (args[1].endsWith("_flowerpot") ? Blocks.FLOWER_POT.defaultBlockState() : Blocks.POTTED_DEAD_BUSH.defaultBlockState()) : jigsawVault ? Blocks.VAULT.defaultBlockState() : jigsawLiquid ? (args[1].endsWith("_liquidwater") ? Blocks.WATER.defaultBlockState() : Blocks.LAVA.defaultBlockState()) : jigsawTuff ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:chiseled_tuff_bricks")).defaultBlockState() : jigsawGrate ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:waxed_copper_grate")).defaultBlockState() : jigsawCopper ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:waxed_oxidized_copper")).defaultBlockState() : jigsawBulb ? net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:waxed_oxidized_copper_bulb")).defaultBlockState() : jigsawCandle ? Blocks.CANDLE.defaultBlockState() : jigsawLantern ? (args[1].endsWith("_soul_lantern") ? Blocks.SOUL_LANTERN.defaultBlockState() : Blocks.LANTERN.defaultBlockState()) : jigsawGlass ? (args[1].endsWith("_pane") ? Blocks.GLASS_PANE.defaultBlockState() : Blocks.GLASS.defaultBlockState()) : Blocks.OAK_PLANKS.defaultBlockState()) : pileActive ? pile.defaultBlockState() : magmaActive ? Blocks.MAGMA_BLOCK.defaultBlockState() : patchActive ? Blocks.WATER.defaultBlockState() : patchVine ? (args[1].endsWith("_clay") ? Blocks.CLAY.defaultBlockState() : Blocks.MOSS_BLOCK.defaultBlockState()) : lakeActive ? (lakeOre ? Blocks.STONE.defaultBlockState() : args[1].endsWith("_sulfur") ? Blocks.SULFUR.defaultBlockState() : args[1].endsWith("_water") ? Blocks.WATER.defaultBlockState() : (args[1].endsWith("_lava") || (lakeMixed && i==1)) ? Blocks.LAVA.defaultBlockState() : Blocks.CAVE_AIR.defaultBlockState()) : lichenActive
                    ? Blocks.GLOW_LICHEN.defaultBlockState().setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,!dryLichen).setValue(net.minecraft.world.level.block.MultifaceBlock.getFaceProperty(net.minecraft.core.Direction.UP),true)
                    : block.defaultBlockState().setValue(net.minecraft.world.level.block.CaveVines.BERRIES,berries);
                if(jigsawBulb)state=state.setValue(net.minecraft.world.level.block.CopperBulbBlock.LIT,args[1].contains("_lit_"));
                if(jigsawVault && args[1].contains("_jigsaw_active_"))state=state.setValue(net.minecraft.world.level.block.VaultBlock.STATE,net.minecraft.world.level.block.entity.vault.VaultState.ACTIVE);
                if(jigsawTrialSpawner && args[1].contains("_jigsaw_active_"))state=state.setValue(net.minecraft.world.level.block.TrialSpawnerBlock.STATE,net.minecraft.world.level.block.entity.trialspawner.TrialSpawnerState.ACTIVE);
                if(jigsawCandle)state=state.setValue(net.minecraft.world.level.block.CandleBlock.CANDLES,3).setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.LIT,args[1].contains("_lit_"));
                if(plantActive){
                    var name=args[1].substring(args[1].indexOf("_plant_")+7);
                    var upper=name.endsWith("_upper"); var lower=name.endsWith("_lower");
                    if(upper || lower)name=name.substring(0,name.lastIndexOf('_'));
                    state=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+name)).defaultBlockState();
                    if(upper || lower)state=state.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.DOUBLE_BLOCK_HALF,upper ? net.minecraft.world.level.block.state.properties.DoubleBlockHalf.UPPER : net.minecraft.world.level.block.state.properties.DoubleBlockHalf.LOWER);
                }
                if(kelpColumn)state=args[1].endsWith("_head") ? Blocks.KELP.defaultBlockState().setValue(net.minecraft.world.level.block.GrowingPlantHeadBlock.AGE,20) : Blocks.KELP_PLANT.defaultBlockState();
                if(roomActive)state=Blocks.CAVE_AIR.defaultBlockState();
                if(mineshaftActive)state=Blocks.CAVE_AIR.defaultBlockState();
                if(lakeSpeleothem && args[1].endsWith("_ice"))state=Blocks.ICE.defaultBlockState();
                if(geodeActive)state=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+args[1].split("_to_",2)[1])).defaultBlockState();
                if(portalActive)state=net.minecraft.core.registries.BuiltInRegistries.BLOCK.getValue(net.minecraft.resources.Identifier.parse("minecraft:"+portalTarget)).defaultBlockState();
                if(args[1].equals("vine_active_head")) state=state.setValue(net.minecraft.world.level.block.GrowingPlantHeadBlock.AGE,7);
                boolean wasEmpty=eastSection.section.hasOnlyAir();
                var old=eastSection.section.setBlockState(0,p[1],p[2],state); w.edits.put(pos,state);
                if(wasEmpty!=eastSection.section.hasOnlyAir()) engine.updateSectionStatus(SectionPos.of(1,0,0),eastSection.section.hasOnlyAir());
                w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,p[1],p[2]);
                boolean changed=LightEngine.hasDifferentLightProperties(old,state);
                if(lakeSpeleothem) {
                    boolean expected=!(args[1].contains("_dry_") && args[1].endsWith("_air") || args[1].contains("_wet_") && (args[1].endsWith("_water") || args[1].endsWith("_ice")));
                    if(changed!=expected)throw new AssertionError("unexpected lake speleothem light check");
                } else if(changed!=(!plantActive && !kelpColumn && (jigsawDecoratedPot || jigsawChain || jigsawSpeleothem ? jigsawWet : jigsawHopper ? false : jigsawPot ? jigsawWater : jigsawGrate ? jigsawWet : jigsawTripwire || jigsawTripwireHook ? jigsawStone : jigsawPressurePlate ? jigsawStone : jigsawButton ? jigsawStone : jigsawLadder ? (jigsawWet || jigsawStone) : jigsawCarpet ? (jigsawWater || jigsawStone) : jigsawCandle ? (jigsawWet || state.getLightEmission()!=0) : (jigsawGate || jigsawDoor || jigsawTrapdoor || jigsawBed || jigsawGlass) ? (jigsawWater || jigsawWet) : jigsawFence ? jigsawWet : (jigsawWood || pileActive || magmaActive || portalActive || patchActive || patchVine || (lakeActive && !lakeOre && !args[1].endsWith("_sulfur")) || lichenActive || (!lakeActive && berries)))))throw new AssertionError("unexpected active light check");
                if(changed)engine.checkBlock(pos);
                if(roomReadd){
                    var replacement=Blocks.CALCITE.defaultBlockState();
                    boolean empty=eastSection.section.hasOnlyAir();
                    var previous=eastSection.section.setBlockState(0,p[1],p[2],replacement); w.edits.put(pos,replacement);
                    if(empty!=eastSection.section.hasOnlyAir())engine.updateSectionStatus(SectionPos.of(1,0,0),eastSection.section.hasOnlyAir());
                    w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,p[1],p[2]);
                    if(!LightEngine.hasDifferentLightProperties(previous,replacement))throw new AssertionError("missing readd light check");
                    engine.checkBlock(pos);
                }
                if(jigsawWet) {
                    var wet=state.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.WATERLOGGED,true);
                    if(jigsawCandle)wet=wet.setValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.LIT,false);
                    var previous=eastSection.section.setBlockState(0,p[1],p[2],wet); w.edits.put(pos,wet);
                    w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,p[1],p[2]);
                    boolean wetChanged=LightEngine.hasDifferentLightProperties(previous,wet); if(wetChanged == jigsawGrate)throw new AssertionError("unexpected waterlogging light check");
                    if(wetChanged)engine.checkBlock(pos);
                }
            }
            stages.add(captureWide(engine)); drain(engine); stages.add(captureWide(engine));
            if(args.length>2 && (args[1].contains("_empty_room_") || args[1].contains("_empty_mineshaft_") || args[1].contains("_empty_geode_"))){
                allocation.add(captureWideAllocation(engine));
                Files.writeString(Path.of(args[2]),allocation.toString());
            }
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(vine){
            var pos=new BlockPos(16,10,8);
            var state=Blocks.CAVE_VINES_PLANT.defaultBlockState().setValue(net.minecraft.world.level.block.CaveVines.BERRIES,!plain);
            boolean wasEmpty=eastSection.section.hasOnlyAir();
            var old=eastSection.section.setBlockState(0,10,8,state);
            w.edits.put(pos,state);
            boolean isEmpty=eastSection.section.hasOnlyAir();
            if(wasEmpty!=isEmpty)throw new AssertionError("section status changed");
            w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,10,8);
            boolean changed=LightEngine.hasDifferentLightProperties(old,state);
            if(changed==plain)throw new AssertionError("unexpected vine light check");
            if(changed)engine.checkBlock(pos);
            stages.add(captureNearby(engine,full));if(!queued)drain(engine);stages.add(captureNearby(engine,full));
            engine.propagateLightSources(new ChunkPos(1,0));drain(engine);stages.add(captureNearby(engine,full));
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(magma){
            var pos=new BlockPos(16,7,8);var old=eastSection.section.setBlockState(0,7,8,Blocks.MAGMA_BLOCK.defaultBlockState());
            w.edits.put(pos,Blocks.MAGMA_BLOCK.defaultBlockState());
            if(!LightEngine.hasDifferentLightProperties(old,Blocks.MAGMA_BLOCK.defaultBlockState()))throw new AssertionError("missing light check");
            w.chunks.get(new ChunkPos(1,0)).sources.update(eastSection,0,7,8);
            engine.checkBlock(pos);stages.add(capture(engine));if(!queued)drain(engine);stages.add(capture(engine));
            engine.propagateLightSources(new ChunkPos(1,0));drain(engine);stages.add(capture(engine));
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(normal){
            // Mirror ProtoChunk.setBlockState's section and light checks.
            boolean wasEmpty=eastSection.section.hasOnlyAir();
            var old=eastSection.section.setBlockState(1,4,8,Blocks.SAND.defaultBlockState());
            w.edits.put(new BlockPos(17,4,8),Blocks.SAND.defaultBlockState());
            boolean isEmpty=eastSection.section.hasOnlyAir();
            if(wasEmpty!=isEmpty) engine.updateSectionStatus(SectionPos.of(1,0,0),isEmpty);
            if(LightEngine.hasDifferentLightProperties(old,Blocks.SAND.defaultBlockState())) throw new AssertionError("unexpected light check");
            drain(engine); stages.add(capture(engine));
            engine.propagateLightSources(new ChunkPos(1,0)); drain(engine); stages.add(capture(engine));
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(ore){
            if(oreActive){
                if(LightEngine.hasDifferentLightProperties(Blocks.DEEPSLATE.defaultBlockState(),Blocks.TUFF.defaultBlockState()))throw new AssertionError("deepslate and tuff light properties differ");
                for(var litter:Blocks.LEAF_LITTER.getStateDefinition().getPossibleStates())
                    if(LightEngine.hasDifferentLightProperties(Blocks.AIR.defaultBlockState(),litter))throw new AssertionError("leaf litter requires light check: "+litter);
                engine.propagateLightSources(new ChunkPos(1,0)); drain(engine); stages.add(capture(engine));
            }
            // OreFeature writes the section directly after INITIALIZE_LIGHT.
            eastSection.section.setBlockState(1,4,8,Blocks.DIAMOND_ORE.defaultBlockState(),false);
            w.edits.put(new BlockPos(17,4,8),Blocks.DIAMOND_ORE.defaultBlockState());
            drain(engine); stages.add(capture(engine));
            if(!oreActive){ engine.propagateLightSources(new ChunkPos(1,0)); drain(engine); stages.add(capture(engine)); }
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(w.mixed){
            engine.propagateLightSources(new ChunkPos(0,0)); drain(engine);
            stages.add(captureMixed(engine,false));
            if(late){
                if(w.lateFar){
                    w.edits.put(new BlockPos(32,10,8),Blocks.STONE.defaultBlockState());
                    w.edits.put(new BlockPos(33,10,8),Blocks.TORCH.defaultBlockState());
                    farSection.section.setBlockState(0,10,8,Blocks.STONE.defaultBlockState());
                    farSection.section.setBlockState(1,10,8,Blocks.TORCH.defaultBlockState());
                }
                w.chunks.get(new ChunkPos(1,0)).sources.fillFrom(eastSection);
                engine.updateSectionStatus(SectionPos.of(1,0,0),false); drain(engine);
                stages.add(captureMixed(engine,w.lateFar));
                engine.propagateLightSources(new ChunkPos(1,0)); drain(engine);
                stages.add(captureMixed(engine,w.lateFar));
                if(w.lateFar){
                    w.chunks.get(new ChunkPos(2,0)).sources.fillFrom(farSection);
                    engine.updateSectionStatus(SectionPos.of(2,0,0),false); drain(engine);
                    stages.add(captureMixed(engine,true));
                    engine.propagateLightSources(new ChunkPos(2,0)); drain(engine);
                    stages.add(captureMixed(engine,true));
                }
                if(lateMulti){
                    w.chunks.get(new ChunkPos(-1,0)).sources.fillFrom(westSection);
                    engine.updateSectionStatus(SectionPos.of(-1,0,0),false); drain(engine);
                    var registeredWest=new JsonArray(); registeredWest.add(capture(engine,0)); registeredWest.add(capture(engine,-1)); registeredWest.add(capture(engine,0,-1)); stages.add(registeredWest);
                    engine.propagateLightSources(new ChunkPos(-1,0)); drain(engine);
                    var activatedWest=new JsonArray(); activatedWest.add(capture(engine,0)); activatedWest.add(capture(engine,-1)); activatedWest.add(capture(engine,0,-1)); stages.add(activatedWest);
                }
                Files.writeString(Path.of(args[0]),stages.toString()); return;
            }
            if(equivalent) w.edits.put(new BlockPos(15,10,-1),Blocks.RED_MUSHROOM.defaultBlockState());
            else w.edits.put(new BlockPos(-1,10,8),Blocks.STONE.defaultBlockState());
            engine.propagateLightSources(new ChunkPos(1,0)); drain(engine);
            var second=new JsonArray(); second.add(capture(engine,0)); second.add(capture(engine,-1)); second.add(capture(engine,0,-1)); stages.add(second);
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        if(partial){
            engine.propagateLightSources(new ChunkPos(1,0)); drain(engine); stages.add(capture(engine));
            // Before INITIALIZE_LIGHT, ProtoChunk.setBlockState neither calls
            // updateSectionStatus nor checkBlock on the light engine.
            w.edits.put(new BlockPos(15,10,8),Blocks.STONE.defaultBlockState());
            drain(engine); stages.add(capture(engine));
            Files.writeString(Path.of(args[0]),stages.toString()); return;
        }
        stages.add(capture(engine));
        for(int x:new int[]{0,1}){ engine.propagateLightSources(new ChunkPos(x,0)); drain(engine); stages.add(capture(engine)); }
        Files.writeString(Path.of(args[0]),stages.toString());
    }
}
