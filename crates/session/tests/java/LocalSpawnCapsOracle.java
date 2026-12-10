import it.unimi.dsi.fastutil.longs.Long2ObjectMap;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LocalMobCapCalculator;

public class LocalSpawnCapsOracle {
    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var player = (ServerPlayer) unsafe.allocateInstance(ServerPlayer.class);
        player.setId(1);
        var near = new ChunkPos(0, 0);
        var far = new ChunkPos(10, 10);
        var playersField = LocalMobCapCalculator.class.getDeclaredField("playersNearChunk");
        playersField.setAccessible(true);
        int[] additions = {0, 1, 4, 5, 9, 10, 14, 15, 19, 20, 69, 70, 71};
        for (var added : MobCategory.values()) {
            for (int amount : additions) {
                var calculator = new LocalMobCapCalculator(null);
                var players = (Long2ObjectMap<List<ServerPlayer>>) playersField.get(calculator);
                players.put(near.pack(), List.of(player));
                players.put(far.pack(), List.of());
                calculator.addMob(far, MobCategory.MONSTER);
                for (int i = 0; i < amount; i++) calculator.addMob(near, added);
                for (var queried : MobCategory.values()) {
                    System.out.printf("L %s %d %s %s %s%n", added.getSerializedName(), amount,
                        queried.getSerializedName(), calculator.canSpawn(queried, near),
                        calculator.canSpawn(queried, far));
                }
            }
        }
    }
}
