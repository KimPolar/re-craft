import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.boss.enderdragon.EndCrystal;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.chunk.*;

public class EndCrystalNbtOracle {
    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null,null,null,null,null,null,false,0L,List.of(),false); }
        @Override public int getNextEntityId() { return 1; }
        @Override public RegistryAccess registryAccess() { return RegistryAccess.EMPTY; }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var palette = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                                   LevelHeightAccessor.create(0, 256), palette, null);
        var uuid = UUID.fromString("01234567-89ab-4cde-8123-456789abcdef");
        int index = 0;
        for (boolean invulnerable : new boolean[]{false, true})
            for (boolean beam : new boolean[]{false, true})
                for (float yaw : new float[]{0.0f, 59.307716f, 268.35556f}) {
                    var crystal = new EndCrystal(level, -33.5, 104.0, 24.5);
                    crystal.setUUID(uuid);
                    crystal.snapTo(-33.5, 104.0, 24.5, yaw, 0.0f);
                    crystal.setPermanentlyInvulnerable(invulnerable);
                    if (beam) crystal.setBeamTarget(new BlockPos(3, 99, -11));
                    chunk.addEntity(crystal);
                    NbtIo.write(chunk.getEntities().getLast(), Path.of(args[0]).resolve(index++ + ".nbt"));
                }
    }
}
