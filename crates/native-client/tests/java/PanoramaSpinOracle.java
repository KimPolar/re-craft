import net.minecraft.client.Minecraft;
import net.minecraft.client.DeltaTracker;
import net.minecraft.client.renderer.GameRenderer;
import net.minecraft.client.renderer.Panorama;
import net.minecraft.client.renderer.state.GameRenderState;
import net.minecraft.client.renderer.state.OptionsRenderState;
import net.minecraft.client.renderer.state.gui.GuiRenderState;

/** Executes the installed client's actual panorama state update without a window. */
public class PanoramaSpinOracle {
    static sun.misc.Unsafe unsafe;

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        var field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    public static void main(String[] args) throws Exception {
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (sun.misc.Unsafe) field.get(null);
        var client = (Minecraft) unsafe.allocateInstance(Minecraft.class);
        var timer = (DeltaTracker.Timer) unsafe.allocateInstance(DeltaTracker.Timer.class);
        var renderer = (GameRenderer) unsafe.allocateInstance(GameRenderer.class);
        var state = (GameRenderState) unsafe.allocateInstance(GameRenderState.class);
        var options = (OptionsRenderState) unsafe.allocateInstance(OptionsRenderState.class);
        var gui = (GuiRenderState) unsafe.allocateInstance(GuiRenderState.class);
        set(Minecraft.class, null, "instance", client);
        set(Minecraft.class, client, "deltaTracker", timer);
        set(Minecraft.class, client, "gameRenderer", renderer);
        set(GameRenderer.class, renderer, "gameRenderState", state);
        set(GameRenderState.class, state, "optionsRenderState", options);
        set(GameRenderState.class, state, "guiRenderState", gui);

        for (float initial : new float[]{-270f, -90f, -89.99f, 0f, 89.99f, 90f, 270f})
            for (int ms : new int[]{0, 16, 50, 100})
                for (double speed : new double[]{0, 0.25, 1}) {
                    var panorama = new Panorama();
                    set(Panorama.class, panorama, "spin", initial * 2.0f);
                    set(DeltaTracker.Timer.class, timer, "realtimeDeltaTicks", (float) ms / 50.0f);
                    options.panoramaSpeed = speed;
                    // The render state is written before the null extractor is used.
                    try { panorama.extractRenderState(null, 800, 600); }
                    catch (NullPointerException expected) { }
                    if (gui.panoramaRenderState == null) throw new AssertionError("no render state");
                    System.out.println("S " + initial + " " + ms + " " + speed + " " + gui.panoramaRenderState.spin());
                    gui.panoramaRenderState = null;
                }
    }
}
