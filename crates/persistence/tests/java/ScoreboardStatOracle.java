import java.nio.file.Path;
import java.util.List;
import java.util.HashSet;
import net.minecraft.SharedConstants;
import net.minecraft.nbt.*;
import net.minecraft.network.chat.Component;
import net.minecraft.server.Bootstrap;
import net.minecraft.stats.Stats;
import net.minecraft.world.item.Items;
import net.minecraft.world.scores.*;
import net.minecraft.world.scores.criteria.ObjectiveCriteria;

/** Capture the 26.3 scoreboard codec and actual statistic score updates. */
public final class ScoreboardStatOracle {
    static final class Board extends Scoreboard {
        ScoreboardSaveData.Packed pack() {
            return new ScoreboardSaveData.Packed(packObjectives(), packPlayerScores(), packDisplaySlots(), packPlayerTeams());
        }
    }

    static CompoundTag document(Board board) {
        var data = ScoreboardSaveData.Packed.CODEC.encodeStart(NbtOps.INSTANCE, board.pack()).getOrThrow();
        var root = new CompoundTag();
        root.putInt("DataVersion", 5023);
        root.put("data", data);
        return root;
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var board = new Board();
        var used = Stats.ITEM_USED.get(Items.SHIELD);
        var broken = Stats.ITEM_BROKEN.get(Items.SHIELD);
        var blocked = Stats.CUSTOM.get(Stats.DAMAGE_BLOCKED_BY_SHIELD);
        var playTime = Stats.CUSTOM.get(Stats.PLAY_TIME);
        var rest = Stats.CUSTOM.get(Stats.TIME_SINCE_REST);
        var deaths = Stats.CUSTOM.get(Stats.DEATHS);
        var first = board.addObjective("used", used, Component.literal("Use"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var second = board.addObjective("used_again", used, Component.literal("Other"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var breakScore = board.addObjective("broken", broken, Component.literal("Broken"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var blockedScore = board.addObjective("blocked", blocked, Component.literal("Blocked"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var playScore = board.addObjective("play", playTime, Component.literal("Play"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var restScore = board.addObjective("rest", rest, Component.literal("Rest"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        board.addObjective("deaths", deaths, Component.literal("Deaths"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var other = board.addObjective("other", ObjectiveCriteria.DUMMY, Component.literal("Other"), ObjectiveCriteria.RenderType.INTEGER, false, null);
        var alex = ScoreHolder.forNameOnly("Alex");
        var steve = ScoreHolder.forNameOnly("Steve");
        board.getOrCreatePlayerScore(alex, first).set(Integer.MAX_VALUE);
        board.getOrCreatePlayerScore(alex, second).set(-2);
        board.getOrCreatePlayerScore(alex, blockedScore).set(23);
        board.getOrCreatePlayerScore(alex, playScore).set(Integer.MAX_VALUE);
        board.getOrCreatePlayerScore(alex, restScore).set(123);
        board.getOrCreatePlayerScore(steve, first).set(44);
        board.getOrCreatePlayerScore(alex, other).set(12);
        board.setDisplayObjective(DisplaySlot.SIDEBAR, first);
        var team = board.addPlayerTeam("blue");
        board.addPlayerToTeam("Alex", team);
        var before = document(board);
        NbtIo.write(before, Path.of(args[0], "scoreboard-before.nbt"));
        board.forAllObjectives(used, alex, score -> score.add(1));
        board.forAllObjectives(broken, alex, score -> score.add(1));
        board.forAllObjectives(blocked, alex, score -> score.add(40));
        board.forAllObjectives(blocked, steve, score -> score.add(0));
        board.forAllObjectives(playTime, alex, score -> score.add(1));
        board.forAllObjectives(deaths, alex, score -> score.add(1));
        board.forAllObjectives(rest, alex, ScoreAccess::reset);
        board.forAllObjectives(rest, steve, ScoreAccess::reset);
        var after = document(board);
        NbtIo.write(after, Path.of(args[0], "scoreboard-after.nbt"));
        out.println("USED " + used.getName());
        out.println("BROKEN " + broken.getName());
        out.println("BLOCKED " + blocked.getName());
        out.println("BEFORE " + before);
        out.println("AFTER " + after);
        if (args.length > 1) {
            var actual = NbtIo.read(Path.of(args[1]));
            var decoded = ScoreboardSaveData.Packed.CODEC.parse(NbtOps.INSTANCE, actual.get("data")).getOrThrow();
            var expected = board.pack();
            if (!new HashSet<>(decoded.objectives()).equals(new HashSet<>(expected.objectives()))
                    || !new HashSet<>(decoded.scores()).equals(new HashSet<>(expected.scores()))
                    || !decoded.displaySlots().equals(expected.displaySlots())
                    || !new HashSet<>(decoded.teams()).equals(new HashSet<>(expected.teams()))) {
                throw new AssertionError("Rust scoreboard differs from Java: " + decoded);
            }
            out.println("VERIFIED");
        }
    }
}
