import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.renderer.item.properties.numeric.Time;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.attribute.EnvironmentAttributes;
import net.minecraft.world.entity.ItemOwner;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.MoonPhase;
import net.minecraft.world.phys.Vec3;

/** Calls the installed client's actual time item property with controlled inputs. */
public class ClockTimeOracle {
    static class World extends ClientLevel {
        long tick;
        EnvironmentAttributeSystem attributes;
        World() { super(null, null, null, null, 0, 0, null, false, 0, 0); }
        @Override public long getGameTime() { return tick; }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
    }

    static class Owner implements ItemOwner {
        final World world;
        Owner(World world) { this.world = world; }
        @Override public Level level() { return world; }
        @Override public Vec3 position() { return new Vec3(2.5, 64.0, -7.25); }
        @Override public float getVisualRotationYInDegrees() { return 0.0f; }
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        var registries = net.minecraft.data.registries.VanillaRegistries.createReloadableLookup(
            net.minecraft.data.registries.VanillaRegistries.createWorldLookup());
        for (var pending : net.minecraft.core.registries.BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(registries))
            pending.apply();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var owner = new Owner(world);
        var randomField = Time.class.getDeclaredField("randomSource");
        randomField.setAccessible(true);
        long randomOffset = unsafe.objectFieldOffset(randomField);
        output.println("I " + net.minecraft.world.item.Items.CLOCK.getDefaultInstance().getMaxStackSize());
        float[] angles = {0.0f, 90.0f, 180.0f, 270.0f, 359.999f, 360.0f, -30.0f, 720.0f};
        MoonPhase[] phases = MoonPhase.values();
        for (var source : Time.TimeSource.values()) {
            for (boolean wobble : new boolean[] {false, true}) {
                var property = new Time(wobble, source);
                var random = RandomSource.create(1234567L);
                unsafe.putObject(property, randomOffset, random);
                for (int n = 0; n < 240; n++) {
                    world.tick = n < 12 ? n / 3 : n / 3 - 7;
                    float angle = angles[n % angles.length];
                    MoonPhase phase = phases[(n * 3) % phases.length];
                    world.attributes = EnvironmentAttributeSystem.builder().addConstantLayer(
                        EnvironmentAttributeMap.builder()
                            .set(EnvironmentAttributes.SUN_ANGLE, angle)
                            .set(EnvironmentAttributes.MOON_PHASE, phase)
                            .build()).build();
                    float value = property.get(ItemStack.EMPTY, world, owner, 99);
                    output.println("C " + source.getSerializedName() + " " + wobble + " "
                        + world.tick + " " + Float.floatToRawIntBits(angle) + " " + phase.index()
                        + " " + Float.floatToRawIntBits(value) + " " + random.nextInt());
                }
                if (property.get(ItemStack.EMPTY, world, null, 0) != 0.0f)
                    throw new AssertionError("missing owner must have value zero");
            }
        }
    }
}
