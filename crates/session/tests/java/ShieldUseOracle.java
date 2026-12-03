import net.minecraft.SharedConstants;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.InteractionResult;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.GameType;

/** Observe the installed shield's use action and blocking delay. */
public final class ShieldUseOracle {
    static final class TestPlayer extends Player {
        ItemStack main, off;
        boolean using;
        InteractionHand hand;

        TestPlayer() { super(null, null); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public ItemStack getItemInHand(InteractionHand hand) {
            return hand == InteractionHand.MAIN_HAND ? main : off;
        }
        @Override public boolean isUsingItem() { return using; }
        @Override public void startUsingItem(InteractionHand hand) {
            if (using) return;
            this.hand = hand;
            useItem = getItemInHand(hand);
            useItemRemaining = useItem.getUseDuration(this);
            using = true;
        }
        void setElapsed(int ticks) { useItemRemaining = useItem.getUseDuration(this) - ticks; }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var reloadable = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(reloadable)) pending.apply();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var player = (TestPlayer) unsafe.allocateInstance(TestPlayer.class);
        out.println("BEGIN_RESULT");
        for (var hand : InteractionHand.values()) for (boolean removed : new boolean[]{false, true}) {
            var shield = new ItemStack(Items.SHIELD);
            if (removed) shield.remove(DataComponents.BLOCKS_ATTACKS);
            player.main = hand == InteractionHand.MAIN_HAND ? shield : ItemStack.EMPTY;
            player.off = hand == InteractionHand.OFF_HAND ? shield : ItemStack.EMPTY;
            player.using = false;
            var result = shield.use(null, player, hand);
            out.printf("U %s %s %s %s %d %s%n", hand, removed,
                result instanceof InteractionResult.Success, player.using,
                shield.getUseDuration(player), shield.getUseAnimation());
            if (player.using) {
                var blocking = shield.get(DataComponents.BLOCKS_ATTACKS);
                out.printf("P %d %s %.9f%n", blocking.blockDelayTicks(),
                    shield.get(DataComponents.USE_EFFECTS).canSprint(),
                    shield.get(DataComponents.USE_EFFECTS).speedMultiplier());
                for (int ticks : new int[]{0, 1, 4, 5, 6, 71999}) {
                    player.setElapsed(ticks);
                    out.printf("T %d %d %s%n", ticks, player.getUseItemRemainingTicks(),
                        player.getItemBlockingWith() != null);
                }
            }
        }
        out.println("END_RESULT");
    }
}
