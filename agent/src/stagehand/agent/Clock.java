package stagehand.agent;

/**
 * The lab's clock for the game. With the fixed clock on, every pass of the game thread's loop is one frame of exactly
 * one step of game time (1/60 s, the frame the game's own timing is made for), whatever the frame costs the machine:
 * the wall clock waits for the game, never the other way round. The rate says how many game seconds pass per wall
 * second; 0 runs frames as fast as the machine allows.
 *
 * The game's gameplay reads of the wall clock ({@link #gameMillis}) read game time instead, on whichever thread they
 * run (a survivor made on the loading thread and judged on the game thread keeps one clock), counted from the wall
 * clock's reading at the first frame. The frame state is written only on the game thread; a rate asked for from any
 * thread is taken up at the next frame.
 */
public final class Clock {
    /** The frame rate the fixed clock runs the game at, and its step. */
    public static final int FRAME_RATE = 60;
    public static final long STEP_NANOS = 1_000_000_000L / FRAME_RATE;
    /** The slowest rate asked for may be (a frame every third of a second, so the game keeps answering), and the fastest. */
    public static final double MIN_RATE = 0.05;
    public static final double MAX_RATE = 10_000;

    private static volatile boolean fixed;
    private static volatile double rate;
    private static volatile double askedRate = Double.NaN;
    private static volatile long gameNanos = 1_000_000_000L;
    private static volatile long frames;
    private static volatile Thread gameThread;
    private static volatile long epochMillis;
    private static volatile long epochGame;
    private static volatile long firstWall;
    private static long paceWall;
    private static long paceGame;

    private Clock() {}

    static void checkRate(double r) {
        if (!(r == 0 || (r >= MIN_RATE && r <= MAX_RATE))) {
            throw new IllegalArgumentException("a rate is 0 (as fast as the machine allows) or from " + MIN_RATE + " to "
                + MAX_RATE + " game seconds per wall second, not " + r);
        }
    }

    static void configure(boolean isFixed, double r) {
        checkRate(r);
        fixed = isFixed;
        rate = r;
    }

    /** The game's code was not as expected: from now on every read is the wall clock's and frames are not paced. */
    static void turnOff() {
        fixed = false;
    }

    /** Called at the start of every pass of the game thread's loop. */
    public static void frame() {
        if (!fixed) return;
        if (gameThread == null) {
            epochMillis = System.currentTimeMillis();
            epochGame = gameNanos;
            firstWall = System.nanoTime();
            gameThread = Thread.currentThread();
        }
        if (!Double.isNaN(askedRate)) {
            synchronized (Clock.class) {
                rate = askedRate;
                askedRate = Double.NaN;
            }
            paceWall = 0;
        }
        long game = gameNanos + STEP_NANOS;
        gameNanos = game;
        frames++;
        // The game's workers in step: whatever is due by now runs, and every worker finishes before the frame.
        Lockstep.step();
        double r = rate;
        if (r <= 0) return;
        long now = System.nanoTime();
        if (paceWall == 0) {
            paceWall = now;
            paceGame = game;
        }
        long due = paceWall + (long) ((game - paceGame) / r);
        if (now - due > 250_000_000L) {
            // Behind by more than a quarter second: the machine cannot keep this rate. Each frame keeps its step; only
            // the debt is forgotten, so a catch-up never runs a long burst faster than asked.
            paceWall = now;
            paceGame = game;
            due = now;
        }
        long wait = due - now;
        if (wait > 0) {
            try {
                Thread.sleep(wait / 1_000_000L, (int) (wait % 1_000_000L));
            } catch (InterruptedException e) {
                // Swallowed (the exception has cleared the flag): kept, it would make every later sleep throw at once
                // and the frames run flat out unasked.
            }
        }
    }

    /** Stands in for System.nanoTime() where the game times its frames. */
    public static long nanoTime() {
        return fixed ? gameNanos : System.nanoTime();
    }

    /** Stands in for System.currentTimeMillis() in the game's gameplay: game time once the fixed clock has begun. */
    public static long gameMillis() {
        if (!fixed || gameThread == null) return System.currentTimeMillis();
        return epochMillis + (gameNanos - epochGame) / 1_000_000L;
    }

    /** Whether the game's loop runs a frame every pass: always with the fixed clock, so each pass is one step. */
    public static boolean uncapped(boolean asSet) {
        return fixed || asSet;
    }

    /** The frame rate the game's code assumes: the fixed clock's own, or 0 to leave the game's setting. */
    public static int lockFps() {
        return fixed ? FRAME_RATE : 0;
    }

    /** The game thread, once the fixed clock's first frame has run. */
    static Thread gameThread() {
        return gameThread;
    }

    public static boolean fixed() {
        return fixed;
    }

    public static double rate() {
        return rate;
    }

    /** Asks for another rate, taken up at the next frame (from any thread: the game's Lua runs on more than one). */
    public static void setRate(double r) {
        checkRate(r);
        synchronized (Clock.class) {
            askedRate = r;
        }
    }

    /** The rate asked for last, taken up or about to be. */
    public static double askedRate() {
        double asked = askedRate;
        return Double.isNaN(asked) ? rate : asked;
    }

    public static long frames() {
        return frames;
    }

    public static double stepSeconds() {
        return STEP_NANOS / 1e9;
    }

    /** Game seconds the fixed clock has run. */
    public static double gameSeconds() {
        return frames * (STEP_NANOS / 1e9);
    }

    /** Wall seconds since the fixed clock's first frame. */
    public static double wallSeconds() {
        return gameThread == null ? 0 : (System.nanoTime() - firstWall) / 1e9;
    }
}
