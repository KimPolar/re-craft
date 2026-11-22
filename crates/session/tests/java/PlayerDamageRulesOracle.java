import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.minecraft.core.Holder;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.DamageTypeTags;
import net.minecraft.tags.TagKey;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageType;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.gamerules.GameRules;

public class PlayerDamageRulesOracle {
    static class World extends ServerLevel {
        GameRules rules;
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public GameRules getGameRules() { return rules; }
    }
    static class TestPlayer extends Player {
        TestPlayer() { super(null, null); }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public ItemStack getItemBySlot(EquipmentSlot slot) { return ItemStack.EMPTY; }
    }
    static class TaggedDamage extends DamageSource {
        int mask;
        TaggedDamage() { super(Holder.direct(new DamageType("test", 0.0f))); }
        @Override public boolean is(TagKey<DamageType> tag) {
            if (tag.equals(DamageTypeTags.IS_DROWNING)) return (mask & 1) != 0;
            if (tag.equals(DamageTypeTags.IS_FALL)) return (mask & 2) != 0;
            if (tag.equals(DamageTypeTags.IS_FIRE)) return (mask & 4) != 0;
            if (tag.equals(DamageTypeTags.IS_FREEZING)) return (mask & 8) != 0;
            return false;
        }
    }
    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe)f.get(null);
        var player = (TestPlayer)unsafe.allocateInstance(TestPlayer.class);
        var type = Entity.class.getDeclaredField("type");
        unsafe.putObject(player, unsafe.objectFieldOffset(type), EntityTypes.PLAYER);
        var world = (World)unsafe.allocateInstance(World.class);
        world.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        var source = new TaggedDamage();
        var rows = new JsonArray();
        for (int tags = 0; tags < 16; tags++) {
            source.mask = tags;
            for (int enabled = 0; enabled < 16; enabled++) {
                world.rules.set(GameRules.DROWNING_DAMAGE, (enabled & 1) != 0, null);
                world.rules.set(GameRules.FALL_DAMAGE, (enabled & 2) != 0, null);
                world.rules.set(GameRules.FIRE_DAMAGE, (enabled & 4) != 0, null);
                world.rules.set(GameRules.FREEZE_DAMAGE, (enabled & 8) != 0, null);
                var row = new JsonObject();
                row.addProperty("tags", tags);
                row.addProperty("enabled", enabled);
                row.addProperty("blocked", player.isInvulnerableTo(world, source));
                rows.add(row);
            }
        }
        Files.writeString(Path.of(args[0]), new Gson().toJson(rows));
    }
}
