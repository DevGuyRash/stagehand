package stagehand.agent;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * The game's worker threads (paths, lighting, chunk streaming, regions) in step with the fixed clock. In the stock game
 * each one keeps its own cadence on the wall clock (the pathfinder twenty cycles a second, lighting its frame rate) and
 * works beside the game thread, so above real time its answers come later in game time, and at any speed when they
 * come depends on the machine. Here a worker's sleeps are game time, every cycle it runs happens between two frames,
 * and the game thread starts a frame only once every worker that is due or at work has finished: the game as on a
 * machine fast enough that its workers always answer by the next frame, the same at any speed.
 *
 * Worker side: {@link #sleep} (a game-time sleep), {@link #sync} (a game-time cadence), {@link #idleWait} (waiting for
 * work), {@link #idleSleep} (waiting for the game thread to take a result). The game thread's {@link #wake} of a worker
 * is held to the next frame, so work it hands over mid-frame is done between frames. {@link #step} is the frame's edge.
 */
public final class Lockstep {
    /** How long the game thread waits for a worker before it reports the delay. */
    static final long PATIENCE_NANOS = 5_000_000_000L;
    private static final boolean REQUIRE_LOCKSTEP = Boolean.getBoolean("stagehand.requireLockstep");
    /** How long the game's clock may stand still (the game is ending, or one frame is that long) before workers go on. */
    static final long STALL_NANOS = 2_000_000_000L;

    private static final Object LOCK = new Object();
    private static final Map<Thread, Worker> WORKERS = new ConcurrentHashMap<>();
    private static final List<Object> WAKES = new ArrayList<>();
    private static volatile long lastStep = System.nanoTime();
    private static volatile long stalledStep;
    private static volatile boolean observing;
    private static final java.util.concurrent.atomic.AtomicBoolean escaped = new java.util.concurrent.atomic.AtomicBoolean();

    static boolean observe() {
        observing = true;
        return true;
    }

    private static void reportEscape() {
        if (observing && escaped.compareAndSet(false, true)) {
            Agent.say("lockstep: worker released during a stalled game clock");
        }
    }

    private static final class Worker {
        final Thread thread;
        boolean idle;
        long wakeAt = Long.MAX_VALUE;
        long nextSlot;
        Object waitingOn;
        long waitedSince;
        boolean warned;

        Worker(Thread thread) {
            this.thread = thread;
        }
    }

    static {
        // Wakes held for the next frame are given at once when frames stop coming (the game is ending and waits for
        // its workers to see their stop flags).
        Thread flusher = new Thread(() -> {
            long seen = lastStep;
            int unchanged = 0;
            while (true) {
                try {
                    Thread.sleep(250);
                } catch (InterruptedException e) {
                    return;
                }
                // A stop-the-world collection also stops this thread. Elapsed wall time alone would release
                // workers on the first poll after GC, before the game thread had a chance to resume.
                long step = lastStep;
                unchanged = step == seen ? unchanged + 1 : 0;
                seen = step;
                if (mayRelease() && unchanged >= STALL_NANOS / 250_000_000L && System.nanoTime() - step > STALL_NANOS) {
                    stalledStep = step;
                    giveWakes(true);
                }
            }
        }, "stagehand-lockstep");
        flusher.setDaemon(true);
        flusher.start();
    }

    private Lockstep() {}

    private static Worker me() {
        return WORKERS.computeIfAbsent(Thread.currentThread(), Worker::new);
    }

    // Before play, loading can need a worker while no frames are running. Once a strict scenario
    // starts, only the next frame may release it. The owner bounds stalled starts, steps and shutdown.
    private static boolean mayRelease() {
        return !REQUIRE_LOCKSTEP || !observing;
    }

    private static boolean stalled() {
        return mayRelease() && lastStep == stalledStep;
    }

    private static void busy(Worker w) {
        w.idle = false;
        w.wakeAt = Long.MAX_VALUE;
        w.warned = false;
    }

    private static void sleepUntil(long target) throws InterruptedException {
        Worker w = me();
        synchronized (LOCK) {
            w.idle = true;
            w.wakeAt = target;
            LOCK.notifyAll();
            try {
                while (Clock.fixed() && Clock.nanoTime() < target) {
                    if (stalled()) {
                        reportEscape();
                        break;
                    }
                    LOCK.wait(100);
                }
            } finally {
                busy(w);
            }
        }
    }

    /** Stands in for a worker's Thread.sleep(ms): ms of game time, ending at a frame's edge (the next one at least). */
    public static void sleep(long ms) throws InterruptedException {
        if (!Clock.fixed()) {
            Thread.sleep(ms);
            return;
        }
        sleepUntil(Clock.nanoTime() + Math.max(ms * 1_000_000L, 1));
    }

    /** Stands in for a worker's Display.sync(fps): one cycle every 1/fps of game time. */
    public static void sync(int fps) throws InterruptedException {
        long period = 1_000_000_000L / Math.max(fps, 1);
        if (!Clock.fixed()) {
            Thread.sleep(period / 1_000_000L);
            return;
        }
        Worker w = me();
        long now = Clock.nanoTime();
        long target = (w.nextSlot == 0 ? now : w.nextSlot) + period;
        w.nextSlot = target;
        sleepUntil(Math.max(target, now + 1));
    }

    /** Stands in for a worker's wait for work (the caller holds o's lock, as for o.wait()). */
    public static void idleWait(Object o) throws InterruptedException {
        if (!Clock.fixed()) {
            o.wait();
            return;
        }
        Worker w = me();
        synchronized (LOCK) {
            w.idle = true;
            w.wakeAt = Long.MAX_VALUE;
            w.waitingOn = o;
            LOCK.notifyAll();
        }
        try {
            o.wait();
        } finally {
            synchronized (LOCK) {
                w.waitingOn = null;
                if (w.idle) busy(w);
            }
        }
    }

    /** Stands in for a worker's sleep while it waits for the game thread to take its result: idle, on the wall clock. */
    public static void idleSleep(long ms) throws InterruptedException {
        if (!Clock.fixed()) {
            Thread.sleep(ms);
            return;
        }
        Worker w = me();
        synchronized (LOCK) {
            w.idle = true;
            w.wakeAt = Long.MAX_VALUE;
            LOCK.notifyAll();
        }
        try {
            Thread.sleep(ms);
        } finally {
            synchronized (LOCK) {
                busy(w);
            }
        }
    }

    /**
     * Before a call in a worker's loop that is not the world's (a save to disk) or that waits for the game thread:
     * frames do not wait for it. Only a thread already in step is a worker; any other caller is left alone.
     */
    public static void idleBegin() {
        Worker w = WORKERS.get(Thread.currentThread());
        if (!Clock.fixed() || w == null) return;
        synchronized (LOCK) {
            w.idle = true;
            w.wakeAt = Long.MAX_VALUE;
            LOCK.notifyAll();
        }
    }

    /** After such a call: the worker is at the world's work again. */
    public static void idleEnd() {
        Worker w = WORKERS.get(Thread.currentThread());
        if (!Clock.fixed() || w == null) return;
        synchronized (LOCK) {
            busy(w);
        }
    }

    /** Stands in for the game's notify of a worker waiting on o (the caller holds o's lock): given at the next frame. */
    public static void wake(Object o) {
        if (!Clock.fixed() || stalled()) {
            if (Clock.fixed()) reportEscape();
            o.notify();
            return;
        }
        synchronized (LOCK) {
            if (!WAKES.contains(o)) WAKES.add(o);
        }
    }

    private static void giveWakes(boolean stalled) {
        List<Object> wakes;
        synchronized (LOCK) {
            if (WAKES.isEmpty() || (stalled && !mayRelease())) return;
            if (stalled) reportEscape();
            wakes = new ArrayList<>(WAKES);
            WAKES.clear();
        }
        for (Object o : wakes) {
            synchronized (o) {
                synchronized (LOCK) {
                    for (Worker w : WORKERS.values()) {
                        if (w.waitingOn == o) busy(w);
                    }
                }
                o.notify();
            }
        }
    }

    /** The frame's edge, on the game thread once its clock has moved: due workers run, and every one finishes first. */
    static void step() {
        lastStep = System.nanoTime();
        giveWakes(false);
        long now = Clock.nanoTime();
        synchronized (LOCK) {
            for (Worker w : WORKERS.values()) w.waitedSince = 0;
            LOCK.notifyAll();
            while (true) {
                Worker waiting = null;
                for (Worker w : WORKERS.values()) {
                    if (!w.thread.isAlive()) {
                        WORKERS.remove(w.thread);
                    } else if (!(w.idle && w.wakeAt > now) && (REQUIRE_LOCKSTEP || !w.warned)) {
                        waiting = w;
                        break;
                    }
                }
                if (waiting == null) return;
                long wall = System.nanoTime();
                // Waiting here is the game at work, not a game that has stopped: workers keep to game time meanwhile.
                lastStep = wall;
                if (waiting.waitedSince == 0) waiting.waitedSince = wall;
                if (!waiting.warned && wall - waiting.waitedSince > PATIENCE_NANOS) {
                    waiting.warned = true;
                    Agent.say("lockstep: " + waiting.thread.getName() + " still at work after "
                        + PATIENCE_NANOS / 1_000_000L + " ms"
                        + (REQUIRE_LOCKSTEP ? "; waiting for it" : "; the frame goes on without it"));
                    if (!REQUIRE_LOCKSTEP) continue;
                }
                try {
                    LOCK.wait(50);
                } catch (InterruptedException e) {
                    // Swallowed, as the clock's own pacing does: the game thread's flag is the game's.
                }
            }
        }
    }
}
