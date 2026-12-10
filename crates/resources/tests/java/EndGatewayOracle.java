import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.TheEndGatewayBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.EndGatewayFeature;

public class EndGatewayOracle {
    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (int x : new int[]{-1,8,15}) for (int y : new int[]{-1,0,8,15,16,30})
            for (int mode = 0; mode < 4; mode++) for (boolean exit : new boolean[]{false,true})
                for (boolean exact : new boolean[]{false,true}) for (long seed : new long[]{0,42}) {
                    var events = new ArrayList<String>();
                    var entities = new HashMap<BlockPos,TheEndGatewayBlockEntity>();
                    var origin = new BlockPos(x,y,8);
                    if (mode == 3) entities.put(origin, new TheEndGatewayBlockEntity(origin, Blocks.END_GATEWAY.defaultBlockState()));
                    int selectedMode = mode;
                    var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                        new Class[]{WorldGenLevel.class}, (object,method,a) -> {
                            var pos = ((BlockPos)a[0]).immutable();
                            if (method.getName().equals("getBlockEntity")) {
                                var entity = entities.get(pos);
                                events.add("G " + pos.getX() + " " + pos.getY() + " " + pos.getZ() + " " + (entity != null));
                                return entity;
                            }
                            if (method.getName().equals("setBlockAndUpdate")) {
                                var state = (BlockState)a[1];
                                boolean accepted = pos.getY() >= 0 && pos.getY() < 16 && selectedMode < 2
                                    && (selectedMode == 0 || (pos.getX() >= 0 && pos.getX() < 16
                                                              && pos.getZ() >= 0 && pos.getZ() < 16));
                                events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ() + " "
                                    + BuiltInRegistries.BLOCK.getKey(state.getBlock()) + " 3 " + accepted);
                                if (accepted && state.is(Blocks.END_GATEWAY))
                                    entities.put(pos,new TheEndGatewayBlockEntity(pos,state));
                                return accepted;
                            }
                            throw new UnsupportedOperationException(method.toString());
                        });
                    var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                    var feature = new EndGatewayFeature(exit ? Optional.of(new BlockPos(100,50,0)) : Optional.empty(), exact);
                    boolean placed = feature.place(world,null,random,origin);
                    out.printf("C %d %d %d %s %s %d %s %d%n",x,y,mode,exit,exact,seed,placed,random.nextLong());
                    for (var event : events) out.println(event);
                    var entity=entities.get(origin);
                    if(entity!=null) {
                        var nbt=entity.saveWithFullMetadata(RegistryAccess.EMPTY);
                        var target=nbt.getIntArray("exit_portal").map(a -> a[0]+","+a[1]+","+a[2]).orElse("none");
                        out.printf("N %s %d %d %d %d %s %s%n",nbt.getString("id").orElseThrow(),
                            nbt.getInt("x").orElseThrow(),nbt.getInt("y").orElseThrow(),nbt.getInt("z").orElseThrow(),
                            nbt.getLong("Age").orElseThrow(),nbt.getBoolean("ExactTeleport").orElse(false),target);
                    }
                }
    }
}
