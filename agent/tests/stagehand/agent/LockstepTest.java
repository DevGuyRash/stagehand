package stagehand.agent;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/** Keep a worker busy beyond the agent's five-second warning and check the actual frame boundary. */
public final class LockstepTest {
    private LockstepTest() {}

    public static void main(String[] args) throws InterruptedException {
        Clock.configure(true, 0);
        Clock.frame();
        Lockstep.observe();
        var released = new CountDownLatch(1);
        Thread sleeper = new Thread(() -> {
            try {
                Lockstep.sleep(1);
                released.countDown();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
        }, "sleeping worker");
        sleeper.setDaemon(true);
        sleeper.start();
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        while (sleeper.getState() != Thread.State.TIMED_WAITING) {
            if (System.nanoTime() > deadline) throw new AssertionError("worker never slept");
            Thread.sleep(1);
        }
        if (released.await(4, TimeUnit.SECONDS)) throw new AssertionError("wall time released a fixed worker");
        Clock.frame();
        if (released.getCount() != 0) throw new AssertionError("the next frame did not wake the worker");

        var working = new CountDownLatch(1);
        var done = new CountDownLatch(1);
        Thread worker = new Thread(() -> {
            try {
                Lockstep.idleSleep(1);
                working.countDown();
                Thread.sleep(7500);
                done.countDown();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
        }, "test worker");
        worker.setDaemon(true);
        worker.start();
        if (!working.await(10, TimeUnit.SECONDS)) throw new AssertionError("worker did not start");
        Clock.frame();
        if (done.getCount() != 0) throw new AssertionError("frame advanced without the worker");
    }
}
