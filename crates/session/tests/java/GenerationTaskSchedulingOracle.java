import java.lang.reflect.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicReference;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.*;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import sun.misc.Unsafe;

public class GenerationTaskSchedulingOracle {
    static Unsafe unsafe;
    static Field taskTarget, taskCancelled, holderTask, startedWork;
    static Method complete, removeTask;
    static ChunkAccess proto;

    static class Holder extends GenerationChunkHolder {
        int level;
        Holder() { super(new ChunkPos(0,0)); }
        @Override public int getTicketLevel() { return level; }
        @Override public int getQueueLevel() { return level; }
        @Override protected void addSaveDependency(CompletableFuture<?> future) {}
        void level(int next, MapView map) { level=next; updateHighestAllowedStatus(map); }
        void request(ChunkStatus stage, MapView map) { scheduleChunkGenerationTask(stage,map); }
        void started(ChunkStatus stage) throws Exception {
            @SuppressWarnings("unchecked") var ref=(AtomicReference<ChunkStatus>)startedWork.get(this);
            ref.set(stage);
        }
        ChunkGenerationTask current() throws Exception {
            @SuppressWarnings("unchecked") var ref=(AtomicReference<ChunkGenerationTask>)holderTask.get(this);
            return ref.get();
        }
    }
    static class MapView extends ChunkMap {
        List<ChunkGenerationTask> tasks;
        MapView() { super(null,null,null,null,null,null,null,null,null,null,0,false); }
        @Override public ChunkGenerationTask scheduleGenerationTask(ChunkStatus status, ChunkPos pos) {
            try {
                var task=(ChunkGenerationTask)unsafe.allocateInstance(ChunkGenerationTask.class);
                taskTarget.set(task,status);
                tasks.add(task);
                return task;
            } catch (Exception error) { throw new RuntimeException(error); }
        }
        String snapshot(Holder holder) throws Exception {
            var states=new ArrayList<String>();
            for(var task:tasks) states.add(((ChunkStatus)taskTarget.get(task)).getName()+":"+taskCancelled.getBoolean(task));
            var current=holder.current();
            return String.join(",",states)+"|"+(current==null?"none":((ChunkStatus)taskTarget.get(current)).getName());
        }
    }
    static MapView map() throws Exception {
        var result=(MapView)unsafe.allocateInstance(MapView.class);
        result.tasks=new ArrayList<>();
        return result;
    }
    static void show(String label, MapView map, Holder holder) throws Exception {
        System.out.println(label+"|"+map.snapshot(holder));
    }
    public static void main(String[] args) throws Exception {
        var output=System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var f=Unsafe.class.getDeclaredField("theUnsafe"); f.setAccessible(true); unsafe=(Unsafe)f.get(null);
        taskTarget=ChunkGenerationTask.class.getDeclaredField("targetStatus"); taskTarget.setAccessible(true);
        taskCancelled=ChunkGenerationTask.class.getDeclaredField("markedForCancellation"); taskCancelled.setAccessible(true);
        holderTask=GenerationChunkHolder.class.getDeclaredField("task"); holderTask.setAccessible(true);
        startedWork=GenerationChunkHolder.class.getDeclaredField("startedWork"); startedWork.setAccessible(true);
        complete=GenerationChunkHolder.class.getDeclaredMethod("completeFuture",ChunkStatus.class,ChunkAccess.class); complete.setAccessible(true);
        removeTask=GenerationChunkHolder.class.getDeclaredMethod("removeTask",ChunkGenerationTask.class); removeTask.setAccessible(true);
        proto=(ChunkAccess)unsafe.allocateInstance(ProtoChunk.class);
        System.out.println("BEGIN_RESULT");

        var map=map(); var holder=new Holder(); holder.level(33,map);
        holder.request(ChunkStatus.INITIALIZE_LIGHT,map); show("init",map,holder);
        holder.request(ChunkStatus.BIOMES,map); show("lower",map,holder);
        holder.request(ChunkStatus.FULL,map); show("promote",map,holder);
        var old=map.tasks.get(0);
        removeTask.invoke(holder,old); show("remove-old",map,holder);
        holder.level(34,map); show("demote-init",map,holder);
        holder.level(35,map); show("demote-biomes",map,holder);
        holder.level(45,map); show("demote-none",map,holder);
        holder.level(33,map); show("promote-level",map,holder);
        holder.request(ChunkStatus.FULL,map); show("request-again",map,holder);
        removeTask.invoke(holder,holder.current()); show("remove-current",map,holder);

        var m2=map(); var h2=new Holder(); h2.level(33,m2);
        h2.request(ChunkStatus.INITIALIZE_LIGHT,m2); h2.request(ChunkStatus.FULL,m2);
        h2.started(ChunkStatus.INITIALIZE_LIGHT); h2.level(34,m2); show("started-init",m2,h2);

        var m3=map(); var h3=new Holder(); h3.level(33,m3);
        h3.request(ChunkStatus.INITIALIZE_LIGHT,m3); h3.request(ChunkStatus.FULL,m3);
        h3.started(ChunkStatus.TERRAIN); h3.level(34,m3); show("started-terrain",m3,h3);

        var m4=map(); var h4=new Holder(); h4.level(33,m4);
        h4.request(ChunkStatus.FULL,m4); h4.level(34,m4); show("only-full",m4,h4);

        var m5=map(); var h5=new Holder(); h5.level(33,m5);
        h5.request(ChunkStatus.INITIALIZE_LIGHT,m5);
        complete.invoke(h5,ChunkStatus.INITIALIZE_LIGHT,proto);
        h5.request(ChunkStatus.INITIALIZE_LIGHT,m5); show("completed-request",m5,h5);

        var m6=map(); var h6=new Holder(); h6.level(33,m6);
        h6.request(ChunkStatus.FULL,m6);
        var oldFull=h6.current();
        h6.level(34,m6);
        h6.level(33,m6);
        h6.request(ChunkStatus.FULL,m6);
        var newFull=h6.current();
        System.out.println("restart|"+taskCancelled.getBoolean(oldFull)+"|"+(oldFull!=newFull)
            +"|"+!taskCancelled.getBoolean(newFull)+"|"+(h6.current()==newFull));
        System.out.println("END_RESULT");
    }
}
