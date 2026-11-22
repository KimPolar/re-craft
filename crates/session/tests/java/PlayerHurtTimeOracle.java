import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.Gson;
import com.mojang.authlib.GameProfile;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.UUID;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.Holder;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.DamageTypeTags;
import net.minecraft.tags.TagKey;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageType;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.level.storage.TagValueOutput;

/** Probe the real 26.3 LivingEntity load, base tick, damage and save paths. */
public class PlayerHurtTimeOracle {
    static final class StopAfterDamage extends RuntimeException { }
    static final class World extends ClientLevel {
        World() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public int getNextEntityId() { return 1; }
    }
    static final class Source extends DamageSource {
        boolean bypass;
        Source() { super(Holder.direct(new DamageType("test", 0.0f))); }
        @Override public boolean is(TagKey<DamageType> tag) {
            return bypass && tag == DamageTypeTags.BYPASSES_COOLDOWN;
        }
    }
    static final class TestPlayer extends Player {
        TestPlayer(World world) { super(world, new GameProfile(new UUID(1, 2), "Oracle")); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override protected void computeSpeed() { }
        @Override public boolean isPassenger() { return false; }
        @Override protected void handlePortal() { }
        @Override public boolean canSpawnSprintParticle() { return false; }
        @Override public boolean isEyeInFluid(TagKey<Fluid> tag) { return false; }
        @Override protected boolean updateFluidInteraction() { return false; }
        @Override public void updateSwimming() { }
        @Override public boolean isInLava() { return false; }
        @Override public void checkBelowWorld() { }
        @Override public void setSharedFlagOnFire(boolean value) { }
        @Override public boolean isAlive() { return false; }
        @Override public boolean isDeadOrDying() { return false; }
        @Override protected void tickEffects() { }
        @Override public boolean isInvulnerableTo(ServerLevel world, DamageSource source) { return false; }
        @Override public boolean isSleeping() { return false; }
        @Override public ItemStack getUseItem() { return ItemStack.EMPTY; }
        @Override public float applyItemBlocking(ServerLevel world, DamageSource source, float amount) { return 0.0f; }
        @Override protected void actuallyHurt(ServerLevel world, DamageSource source, float amount) { }
        @Override protected void resolveMobResponsibleForDamage(DamageSource source) { throw new StopAfterDamage(); }
        void setLast(float value) { lastHurt = value; }
    }

    private static short saved(TestPlayer player, RegistryAccess registry) {
        var output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registry);
        player.saveWithoutId(output);
        return output.buildResult().getShortOr("HurtTime", (short) 999);
    }

    public static void main(String[] args) throws Throwable {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(lookup)) pending.apply();
        var registry = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        var player = new TestPlayer(world);
        var hurt = MethodHandles.privateLookupIn(LivingEntity.class, MethodHandles.lookup())
                .findSpecial(LivingEntity.class, "hurtServer", MethodType.methodType(boolean.class,
                        ServerLevel.class, DamageSource.class, float.class), LivingEntity.class)
                .bindTo(player);
        var rows = new JsonArray();
        for (short initial : new short[]{-32768, -1, 0, 1, 2, 10, 32767}) {
            var input = new CompoundTag();
            input.putShort("HurtTime", initial);
            player.load(TagValueInput.create(ProblemReporter.DISCARDING, registry, input));
            int loaded = player.hurtTime;
            for (int ticks : new int[]{0, 1, 5, 15}) {
                player.hurtTime = loaded;
                for (int i = 0; i < ticks; i++) player.baseTick();
                var row = new JsonObject();
                row.addProperty("kind", "tick"); row.addProperty("initial", initial);
                row.addProperty("ticks", ticks); row.addProperty("loaded", loaded);
                row.addProperty("result", player.hurtTime); row.addProperty("saved", saved(player, registry));
                rows.add(row);
            }
        }
        var source = new Source();
        for (int initial : new int[]{-1, 0, 3, 10}) for (int cooldown : new int[]{0, 15})
        for (boolean bypass : new boolean[]{false, true}) for (float amount : new float[]{1.0f, 3.0f}) {
            player.hurtTime = initial; player.damageCooldownTime = cooldown; player.setLast(2.0f);
            source.bypass = bypass;
            boolean accepted;
            try { accepted = (boolean) hurt.invokeExact((ServerLevel) null, (DamageSource) source, amount); }
            catch (StopAfterDamage expected) { accepted = true; }
            var row = new JsonObject();
            row.addProperty("kind", "damage"); row.addProperty("initial", initial);
            row.addProperty("cooldown", cooldown); row.addProperty("bypass", bypass);
            row.addProperty("amount", amount); row.addProperty("accepted", accepted);
            row.addProperty("result", player.hurtTime); row.addProperty("saved", saved(player, registry));
            player.baseTick();
            row.addProperty("after_tick", player.hurtTime); row.addProperty("saved_after_tick", saved(player, registry));
            rows.add(row);
        }
        Files.writeString(Path.of(args[0]), new Gson().toJson(rows));
    }
}
