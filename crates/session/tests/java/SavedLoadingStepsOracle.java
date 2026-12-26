import java.lang.reflect.Field;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.chunk.ImposterProtoChunk;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.status.ChunkPyramid;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import sun.misc.Unsafe;

public class SavedLoadingStepsOracle {
    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        Unsafe unsafe = (Unsafe) unsafeField.get(null);
        var levelChunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
        var chunk = (ImposterProtoChunk) unsafe.allocateInstance(ImposterProtoChunk.class);
        Field wrapped = ImposterProtoChunk.class.getDeclaredField("wrapped");
        wrapped.setAccessible(true);
        wrapped.set(chunk, levelChunk);
        System.out.println("BEGIN_RESULT");
        for (var status : new ChunkStatus[] {
                ChunkStatus.STRUCTURE_REFERENCES,
                ChunkStatus.BIOMES,
                ChunkStatus.TERRAIN,
                ChunkStatus.FEATURES,
        }) {
            var step = ChunkPyramid.LOADING_PYRAMID.getStepTo(status);
            var result = step.apply(null, null, chunk);
            System.out.println(status.getName() + "|" + result.isDone() + "|"
                    + (result.join() == chunk) + "|" + chunk.getPersistedStatus().getName()
                    + "|" + (chunk.getWrapped() == levelChunk));
        }
        System.out.println("END_RESULT");
    }
}
