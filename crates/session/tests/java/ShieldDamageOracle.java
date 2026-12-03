import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.Optional;
import java.util.Collection;
import java.util.Collections;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderSet;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.sounds.SoundSource;
import net.minecraft.stats.Stat;
import net.minecraft.tags.DamageTypeTags;
import net.minecraft.tags.TagKey;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageType;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.component.BlocksAttacks;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;
import net.minecraft.util.RandomSource;

/** Observe actual shield geometry, durability and damage-cooldown ordering. */
public final class ShieldDamageOracle {
    static final class TestLevel extends ServerLevel {
        RandomSource random;
        int blockSounds;
        int damageEvents;
        TestLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public long getGameTime() { return 0; }
        @Override public void broadcastDamageEvent(Entity entity, DamageSource source) { damageEvents++; }
        @Override public void playSound(Entity player, double x, double y, double z,
                Holder<SoundEvent> sound, SoundSource category, float volume, float pitch) {
            blockSounds++;
        }
    }
    static final class Source extends DamageSource {
        Vec3 position;
        boolean bypassCooldown;
        Source(Holder<DamageType> type) { super(type); }
        @Override public Vec3 getSourcePosition() { return position; }
        @Override public boolean is(TagKey<DamageType> tag) {
            return bypassCooldown && tag == DamageTypeTags.BYPASSES_COOLDOWN;
        }
    }
    static final class TestPlayer extends Player {
        Level world;
        float yaw;
        float applied;
        float blocked;
        int itemUsed;
        int broken;
        int knockbacks;
        int hurtSounds;
        int marked;
        boolean using;
        TestPlayer() { super(null, null); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public Level level() { return world; }
        @Override public boolean isUsingItem() { return using; }
        @Override public InteractionHand getUsedItemHand() { return InteractionHand.OFF_HAND; }
        @Override public float getYHeadRot() { return yaw; }
        @Override public Vec3 position() { return Vec3.ZERO; }
        @Override public boolean isDeadOrDying() { return false; }
        @Override public boolean isInvulnerableTo(ServerLevel level, DamageSource source) { return false; }
        @Override public boolean isSleeping() { return false; }
        @Override public void awardStat(Stat<?> stat) { itemUsed++; }
        @Override public void onEquippedItemBroken(ItemStack stack, EquipmentSlot slot) { broken++; }
        @Override public float applyItemBlocking(ServerLevel level, DamageSource source, float amount) {
            blocked = super.applyItemBlocking(level, source, amount);
            return blocked;
        }
        @Override protected void actuallyHurt(ServerLevel level, DamageSource source, float amount) {
            applied = amount;
        }
        @Override protected void resolveMobResponsibleForDamage(DamageSource source) {
        }
        @Override protected Player resolvePlayerResponsibleForDamage(DamageSource source) { return null; }
        @Override public Collection<MobEffectInstance> getActiveEffects() { return Collections.emptyList(); }
        @Override public void dealDefaultKnockback(DamageSource source, float amount, boolean blocked) {
            knockbacks++;
        }
        @Override protected void markHurt() { marked++; }
        @Override protected void playHurtSound(DamageSource source) { hurtSounds++; }
        void setup(ItemStack shield, int elapsed, int cooldown, float last, float yaw) {
            this.useItem = shield;
            this.useItemRemaining = 72000 - elapsed;
            this.using = true;
            this.damageCooldownTime = cooldown;
            this.lastHurt = last;
            this.hurtTime = -1;
            this.yaw = yaw;
            this.applied = -1;
            this.blocked = 0;
            this.itemUsed = 0;
            this.broken = 0;
            this.knockbacks = 0;
            this.hurtSounds = 0;
            this.marked = 0;
        }
        float last() { return lastHurt; }
    }

    public static void main(String[] args) throws Throwable {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var reloadable = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(reloadable)) pending.apply();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
        level.random = RandomSource.create(1234L);
        var player = (TestPlayer) unsafe.allocateInstance(TestPlayer.class);
        var positionField = Entity.class.getDeclaredField("position");
        positionField.setAccessible(true);
        positionField.set(player, Vec3.ZERO);
        player.world = level;
        var type = Holder.direct(new DamageType("test", 0));
        var source = new Source(type);
        var hurt = MethodHandles.privateLookupIn(LivingEntity.class, MethodHandles.lookup())
            .findSpecial(LivingEntity.class, "hurtServer", MethodType.methodType(boolean.class,
                ServerLevel.class, DamageSource.class, float.class), LivingEntity.class).bindTo(player);
        Vec3[] positions = {new Vec3(0, 0, 1), new Vec3(1, 0, 0), new Vec3(0, 0, -1),
            new Vec3(-1, 0, 0), new Vec3(0, 5, 0), null};
        out.println("BEGIN_RESULT");
        for (int elapsed : new int[]{0, 4, 5, 6})
            for (float yaw : new float[]{0, 45, 90, 180})
                for (int direction = 0; direction < positions.length; direction++)
                    for (float amount : new float[]{1f, 2.999f, 3f, 4f, 8f})
                        for (int initial : new int[]{0, 335})
                            for (int cooldown : new int[]{0, 15})
                                for (boolean bypass : new boolean[]{false, true}) {
                                    var shield = new ItemStack(Items.SHIELD);
                                    shield.set(DataComponents.DAMAGE, initial);
                                    var original = shield.get(DataComponents.BLOCKS_ATTACKS);
                                    shield.set(DataComponents.BLOCKS_ATTACKS, new BlocksAttacks(
                                        original.blockDelaySeconds(), original.disableCooldownScale(),
                                        original.damageReductions(), original.itemDamage(),
                                        bypass ? Optional.of(HolderSet.direct(type)) : Optional.empty(),
                                        original.blockSound(), original.disableSound()));
                                    player.setup(shield, elapsed, cooldown, 2f, yaw);
                                    source.position = positions[direction];
                                    source.bypassCooldown = false;
                                    level.blockSounds = 0;
                                    level.damageEvents = 0;
                                    boolean accepted = (boolean) hurt.invokeExact((ServerLevel) level, (DamageSource) source, amount);
                                    out.printf("D %d %.1f %d %.3f %d %d %s %s %.6f %.6f %d %.6f %d %d %d %d %d %d %d %d %d%n",
                                        elapsed, yaw, direction, amount, initial, cooldown, bypass,
                                        accepted, player.blocked, player.applied, player.damageCooldownTime,
                                        player.last(), player.hurtTime, shield.isEmpty() ? -1 : shield.getDamageValue(),
                                        player.itemUsed, player.broken, level.blockSounds, level.damageEvents,
                                        player.knockbacks, player.hurtSounds, player.marked);
                                }
        out.println("END_RESULT");
    }
}
