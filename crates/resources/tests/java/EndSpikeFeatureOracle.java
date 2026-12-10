import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.boss.enderdragon.EndCrystal;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.EndSpikeFeature;

public class EndSpikeFeatureOracle {
    static class FakeLevel extends ServerLevel {
        boolean enabled;
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public FeatureFlagSet enabledFeatures() { return enabled ? FeatureFlags.VANILLA_SET : FeatureFlagSet.of(); }
        @Override public int getNextEntityId() { return 1; }
    }

    static String key(BlockState state) {
        var properties = new TreeMap<String, String>();
        state.getValues().forEach(entry -> properties.put(entry.property().getName(), entry.valueName()));
        var result = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        properties.forEach((name, value) -> result.append(name).append('=').append(value).append(';'));
        return result.toString();
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var server = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        for (int variant = 0; variant < 2; variant++) for (boolean guarded : new boolean[]{false, true})
            for (int mode = 0; mode < 6; mode++) for (long seed : new long[]{0, 42}) {
                server.enabled = mode != 4;
                int minY = variant == 0 ? 0 : 64;
                int radius = variant == 0 ? 2 : 5;
                int height = variant == 0 ? 76 : 103;
                int centerX = 15, centerZ = 8;
                var spike = new EndSpikeFeature.EndSpike(centerX, centerZ, radius, height, guarded);
                var beam = guarded ? Optional.of(new BlockPos(3, 99, -11)) : Optional.<BlockPos>empty();
                var events = new ArrayList<String>();
                var blocks = new HashMap<BlockPos, BlockState>();
                int restriction = mode;
                var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                    new Class[]{WorldGenLevel.class}, (object, method, arguments) -> switch (method.getName()) {
                        case "getMinY" -> minY;
                        case "getLevel" -> server;
                        case "getBlockState" -> blocks.getOrDefault(((BlockPos) arguments[0]).immutable(),
                                                                     Blocks.AIR.defaultBlockState());
                        case "setBlockAndUpdate" -> {
                            var pos = ((BlockPos) arguments[0]).immutable();
                            var state = (BlockState) arguments[1];
                            boolean accepted = restriction != 2 && (restriction != 1
                                || ((pos.getX() >> 4) == (centerX >> 4) && (pos.getZ() >> 4) == (centerZ >> 4)));
                            events.add("W " + pos.getX() + " " + pos.getY() + " " + pos.getZ() + " "
                                + key(state) + " " + accepted);
                            if (accepted) blocks.put(pos, state);
                            yield accepted;
                        }
                        case "addFreshEntity" -> {
                            var crystal = (EndCrystal) arguments[0];
                            var target = crystal.getBeamTarget();
                            events.add("E " + crystal.getX() + " " + crystal.getY() + " " + crystal.getZ()
                                + " " + Float.floatToRawIntBits(crystal.getYRot())
                                + " " + crystal.isPermanentlyInvulnerable() + " "
                                + (target == null ? "none" : target.getX() + "," + target.getY() + "," + target.getZ()));
                            yield restriction != 5;
                        }
                        default -> throw new UnsupportedOperationException(method.toString());
                    });
                var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
                var origin = new BlockPos(centerX + (mode == 3 ? 16 : 0), 0, centerZ);
                boolean placed = new EndSpikeFeature(List.of(spike), guarded, beam).place(world, null, random, origin);
                out.printf("C %d %s %d %d %s %d%n", variant, guarded, mode, seed, placed, random.nextLong());
                for (var event : events) out.println(event);
            }
    }
}
