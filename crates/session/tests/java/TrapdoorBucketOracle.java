import com.google.gson.*;
import java.nio.file.*;
import java.util.*;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.sounds.*;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.*;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.item.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.*;
import net.minecraft.world.phys.*;

/** Probe Java 26.3 bucket placement and pickup on every trapdoor state. */
public class TrapdoorBucketOracle {
    static final BlockPos TARGET=BlockPos.ZERO, ADJACENT=TARGET.south();
    static class Player extends ServerPlayer {
        boolean sneak;
        Player() { super(null,null,null,null); }
        @Override public boolean isShiftKeyDown() { return sneak; }
    }
    static class World extends ClientLevel {
        Map<BlockPos,BlockState> blocks;
        EnvironmentAttributeSystem environment;
        RandomSource rng;
        SoundEvent sound;
        SoundSource category;
        BlockPos soundPosition;
        float volume,pitch;
        List<String> events;
        List<String> scheduled;
        int writes,flags;
        World() { super(null,null,null,null,0,0,null,false,0L,0); }
        @Override public BlockState getBlockState(BlockPos pos) { return blocks.getOrDefault(pos,Blocks.AIR.defaultBlockState()); }
        @Override public boolean isClientSide() { return false; }
        @Override public boolean setBlock(BlockPos pos,BlockState state,int flags,int depth) {
            if(getBlockState(pos)==state) return false;
            blocks.put(pos,state); writes++; this.flags=flags; return true;
        }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return environment; }
        @Override public RandomSource getRandom() { return rng; }
        @Override public void playSound(Entity source,BlockPos pos,SoundEvent sound,SoundSource category,float volume,float pitch) {
            this.sound=sound; this.category=category; soundPosition=pos; this.volume=volume; this.pitch=pitch;
        }
        @Override public void scheduleTick(BlockPos pos,Fluid fluid,int delay) {
            scheduled.add(pos.getZ()+":"+delay+":"+BuiltInRegistries.FLUID.getKey(fluid));
        }
        @Override public void gameEvent(Holder<GameEvent> event,Vec3 pos,GameEvent.Context context) {
            events.add((event==GameEvent.FLUID_PLACE?"place":"other")+":"+(int)Math.floor(pos.z)+":"+(context.sourceEntity()==null?"none":"player")+":"+(context.affectedState()==null?"none":"block"));
        }
    }
    static JsonObject props(BlockState state) {
        JsonObject result=new JsonObject();
        state.getValues().forEach(v->result.addProperty(v.property().getName(),v.valueName()));
        return result;
    }
    static void reset(World world,BlockState state,boolean evaporates) {
        world.blocks=new HashMap<>(); world.blocks.put(TARGET,state);
        world.environment=EnvironmentAttributeSystem.builder().addConstantLayer(EnvironmentAttributes.WATER_EVAPORATES,base->evaporates).build();
        world.rng=RandomSource.create(123); world.sound=null; world.category=null; world.soundPosition=null;
        world.events=new ArrayList<>(); world.scheduled=new ArrayList<>(); world.writes=0; world.flags=-1;
    }
    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion(); net.minecraft.server.Bootstrap.bootStrap();
        var registries=net.minecraft.data.registries.VanillaRegistries.createReloadableLookup(net.minecraft.data.registries.VanillaRegistries.createWorldLookup());
        for(var pending:BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(registries)) pending.apply();
        var bindTags=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class); bindTags.setAccessible(true);
        bindTags.invoke(BuiltInRegistries.FLUID.wrapAsHolder(Fluids.WATER),List.of(net.minecraft.tags.FluidTags.WATER));
        bindTags.invoke(BuiltInRegistries.FLUID.wrapAsHolder(Fluids.LAVA),List.of(net.minecraft.tags.FluidTags.LAVA));
        var f=sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); f.setAccessible(true); var unsafe=(sun.misc.Unsafe)f.get(null);
        var world=(World)unsafe.allocateInstance(World.class); var player=(Player)unsafe.allocateInstance(Player.class);
        var out=new JsonArray();
        for(var block:BuiltInRegistries.BLOCK) {
            if(!(block instanceof TrapDoorBlock)) continue;
            String id=BuiltInRegistries.BLOCK.getKey(block).toString();
            var waterlogged=(SimpleWaterloggedBlock)block;
            for(var state:block.getStateDefinition().getPossibleStates()) {
                for(boolean sneak:new boolean[]{false,true}) for(boolean evaporates:new boolean[]{false,true}) {
                    reset(world,state,evaporates); player.sneak=sneak;
                    var hit=new BlockHitResult(new Vec3(0.5,0.5,1.0),Direction.SOUTH,TARGET,false);
                    boolean success=((BucketItem)Items.WATER_BUCKET).emptyContents(player,world,TARGET,hit);
                    JsonObject row=new JsonObject(); row.addProperty("kind","empty"); row.addProperty("id",id);
                    row.add("before",props(state)); row.addProperty("sneak",sneak); row.addProperty("evaporates",evaporates);
                    row.addProperty("success",success); row.add("after",props(world.getBlockState(TARGET)));
                    row.addProperty("adjacent",BuiltInRegistries.BLOCK.getKey(world.getBlockState(ADJACENT).getBlock()).toString());
                    row.addProperty("writes",world.writes); row.addProperty("flags",world.flags);
                    row.add("ticks",new Gson().toJsonTree(world.scheduled)); row.add("events",new Gson().toJsonTree(world.events));
                    row.addProperty("sound",world.sound==null?null:world.sound.location().toString());
                    row.addProperty("sound_z",world.soundPosition==null?999:world.soundPosition.getZ());
                    row.addProperty("volume_bits",Float.floatToRawIntBits(world.volume));
                    row.addProperty("pitch_bits",Float.floatToRawIntBits(world.pitch));
                    row.addProperty("next_random",world.rng.nextInt()); out.add(row);
                }
                reset(world,state,false);
                var item=waterlogged.pickupBlock(null,world,TARGET,state);
                JsonObject row=new JsonObject(); row.addProperty("kind","pickup"); row.addProperty("id",id);
                row.add("before",props(state)); row.add("after",props(world.getBlockState(TARGET)));
                row.addProperty("water_bucket",item.is(Items.WATER_BUCKET)); row.addProperty("writes",world.writes);
                row.addProperty("flags",world.flags); row.add("ticks",new Gson().toJsonTree(world.scheduled));
                row.addProperty("sound",waterlogged.getPickupSound().orElseThrow().location().toString());
                row.addProperty("can_water",waterlogged.canPlaceLiquid(null,world,TARGET,state,Fluids.WATER));
                row.addProperty("can_lava",waterlogged.canPlaceLiquid(null,world,TARGET,state,Fluids.LAVA));
                out.add(row);
            }
        }
        Files.writeString(Path.of(args[0]),new GsonBuilder().serializeNulls().create().toJson(out));
    }
}
