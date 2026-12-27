import java.util.ArrayList;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.stats.Stat;
import net.minecraft.stats.Stats;
import net.minecraft.stats.StatsCounter;
import net.minecraft.resources.Identifier;

/**
 * Exercise the original ServerPlayer.doTick statistic branches. The test agent
 * removes the unrelated player/food work before those branches and the network
 * work after them, leaving the original branch and award bytecode intact.
 */
public final class PlayerTimeStatisticsOracle {
    static final class Player extends ServerPlayer {
        StatsCounter stats;
        boolean spectator, touching, alive, crouching, sleeping;
        StringBuilder awards;
        Player() { super(null, null, null, null); }
        @Override public boolean isSpectator() { return spectator; }
        @Override public boolean touchingUnloadedChunk() { return touching; }
        @Override public boolean isAlive() { return alive; }
        @Override public boolean isDiscrete() { return crouching; }
        @Override public boolean isSleeping() { return sleeping; }
        @Override public void awardStat(Stat<?> stat, int amount) {
            stats.increment(this, stat, amount);
            if (stat == Stats.CUSTOM.get(Stats.PLAY_TIME)) awards.append('P');
            else if (stat == Stats.CUSTOM.get(Stats.TOTAL_WORLD_TIME)) awards.append('W');
            else if (stat == Stats.CUSTOM.get(Stats.TIME_SINCE_DEATH)) awards.append('D');
            else if (stat == Stats.CUSTOM.get(Stats.CROUCH_TIME)) awards.append('C');
            else if (stat == Stats.CUSTOM.get(Stats.TIME_SINCE_REST)) awards.append('R');
            else throw new AssertionError("unexpected award " + stat);
        }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var player = (Player) unsafe.allocateInstance(Player.class);
        if (!PlayerTimeStatisticsAgent.transformed) throw new AssertionError("doTick was not transformed");
        Identifier[] ids = {Stats.PLAY_TIME, Stats.TOTAL_WORLD_TIME, Stats.TIME_SINCE_DEATH,
                            Stats.CROUCH_TIME, Stats.TIME_SINCE_REST};
        for (boolean spectator : new boolean[]{false, true})
            for (boolean touching : new boolean[]{false, true})
                for (boolean alive : new boolean[]{false, true})
                    for (boolean crouching : new boolean[]{false, true})
                        for (boolean sleeping : new boolean[]{false, true})
                            for (int initial : new int[]{-1, 0, Integer.MAX_VALUE - 1, Integer.MAX_VALUE}) {
                                player.spectator = spectator;
                                player.touching = touching;
                                player.alive = alive;
                                player.crouching = crouching;
                                player.sleeping = sleeping;
                                player.stats = new StatsCounter();
                                player.awards = new StringBuilder();
                                for (var id : ids) player.stats.setValue(player, Stats.CUSTOM.get(id), initial);
                                player.doTick();
                                var values = new ArrayList<String>();
                                for (var id : ids) values.add(Integer.toString(player.stats.getValue(Stats.CUSTOM.get(id))));
                                out.println("CASE " + (spectator ? 1 : 0) + " " + (touching ? 1 : 0) + " "
                                    + (alive ? 1 : 0) + " " + (crouching ? 1 : 0) + " " + (sleeping ? 1 : 0)
                                    + " " + initial + " " + String.join(" ", values) + " "
                                    + (player.awards.length() == 0 ? "-" : player.awards));
                            }
    }
}
