import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.levelgen.feature.EndSpikeFeature;

public class EndSpikeLayoutOracle {
    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var seeds = new ArrayList<Long>(List.of(0L, 1L, 42L, -1L, Long.MIN_VALUE, Long.MAX_VALUE));
        for (long n = 0; n < 2048; n++) seeds.add(n * 0x9e3779b97f4a7c15L);
        for (long seed : seeds) {
            var level = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class[]{WorldGenLevel.class}, (object, method, arguments) -> {
                    if (method.getName().equals("getSeed")) return seed;
                    throw new UnsupportedOperationException(method.toString());
                });
            var spikes = EndSpikeFeature.getSpikesForLevel(level);
            out.printf("C %d%n", seed);
            for (var spike : spikes) {
                var center = new BlockPos(spike.getCenterX(), 0, spike.getCenterZ());
                var other = center.offset(16, 0, -16);
                int x = Math.floorDiv(spike.getCenterX(), 16) * 16;
                int z = Math.floorDiv(spike.getCenterZ(), 16) * 16;
                out.printf("S %d %d %d %d %s %s %s %s %s %s %s%n", spike.getCenterX(), spike.getCenterZ(),
                    spike.getRadius(), spike.getHeight(), spike.isGuarded(),
                    spike.isCenterWithinChunk(center), spike.isCenterWithinChunk(other),
                    spike.isCenterWithinChunk(new BlockPos(x, 0, z)),
                    spike.isCenterWithinChunk(new BlockPos(x + 15, 0, z + 15)),
                    spike.isCenterWithinChunk(new BlockPos(x - 1, 0, z)),
                    spike.isCenterWithinChunk(new BlockPos(x, 0, z - 1)));
            }
        }
    }
}
