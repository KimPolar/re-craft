import java.io.DataInput;
import java.io.DataInputStream;
import java.io.DataOutput;
import java.io.DataOutputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.ListTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.ticks.LevelChunkTicks;
import net.minecraft.world.ticks.SavedTick;

/** Round-trip ticks from a privately saved chunk with the 26.3 codecs. */
public class PendingSavedTickNbtOracle {
    public static void main(String[] args) throws Exception {
        var outputStream = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        net.minecraft.nbt.CompoundTag chunk;
        try (var input = new DataInputStream(Files.newInputStream(Path.of(args[0])))) {
            chunk = NbtIo.read((DataInput) input);
        }
        var blockCodec = SavedTick.codec(BuiltInRegistries.BLOCK.byNameCodec());
        var fluidCodec = SavedTick.codec(BuiltInRegistries.FLUID.byNameCodec());
        var blocks = new ArrayList<SavedTick<Block>>();
        var fluids = new ArrayList<SavedTick<Fluid>>();
        for (var tag : chunk.getList("block_ticks").orElseThrow()) {
            blocks.add(blockCodec.parse(NbtOps.INSTANCE, tag).getOrThrow());
        }
        for (var tag : chunk.getList("fluid_ticks").orElseThrow()) {
            fluids.add(fluidCodec.parse(NbtOps.INSTANCE, tag).getOrThrow());
        }
        var blockQueue = new LevelChunkTicks<Block>(blocks);
        var fluidQueue = new LevelChunkTicks<Fluid>(fluids);
        if (!blockQueue.pack(100L).equals(blocks) || !fluidQueue.pack(100L).equals(fluids)) {
            throw new AssertionError("pending tick list changed before activation");
        }
        blockQueue.unpack(100L);
        fluidQueue.unpack(100L);
        if (!blockQueue.pack(100L).equals(blocks) || !fluidQueue.pack(100L).equals(fluids)) {
            throw new AssertionError("tick list changed during activation");
        }
        var blockTags = new ListTag();
        for (var tick : blocks) {
            blockTags.add(blockCodec.encodeStart(NbtOps.INSTANCE, tick).getOrThrow());
        }
        var fluidTags = new ListTag();
        for (var tick : fluids) {
            fluidTags.add(fluidCodec.encodeStart(NbtOps.INSTANCE, tick).getOrThrow());
        }
        chunk.put("block_ticks", blockTags);
        chunk.put("fluid_ticks", fluidTags);
        try (var output = new DataOutputStream(Files.newOutputStream(Path.of(args[1])))) {
            NbtIo.write(chunk, (DataOutput) output);
        }
        outputStream.println("TICKS " + blocks.size() + " " + fluids.size());
    }
}
