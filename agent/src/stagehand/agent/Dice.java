package stagehand.agent;

import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.ThreadLocalRandom;

/**
 * The game's chance from the lab's seed, so a run plays out the same each time it is given the same seed. The game
 * seeds its generators (Rand and Lua's ZombRand, CellularAutomatonRNG) from entropy through PZSeedGenerator, and a few
 * of its classes and Kahlua's roll their own (new Random(), Math.random(), ThreadLocalRandom, Collections.shuffle):
 * with dice on, every one of them draws from this seed instead, in the order the game asks.
 */
public final class Dice {
    private record Epoch(long seed) {}

    private static volatile Epoch epoch;
    private static long seed;
    private static long count;
    private static Random shared = new Random();

    private Dice() {}

    static synchronized void configure(long s) {
        seed = s;
        count = 0;
        shared = new Random(next());
        // Identity, not seed equality: a reseed to the same number restarts a worker's stream too.
        epoch = new Epoch(s);
    }

    public static boolean on() {
        return epoch != null;
    }

    public static synchronized long seed() {
        return seed;
    }

    /** The next seed of the sequence (splitmix64 over the lab's seed). */
    static synchronized long next() {
        long z = seed + (++count) * 0x9E3779B97F4A7C15L;
        z = (z ^ (z >>> 30)) * 0xBF58476D1CE4E5B9L;
        z = (z ^ (z >>> 27)) * 0x94D049BB133111EBL;
        return z ^ (z >>> 31);
    }

    /** One cached epoch and stream per worker, replaced lazily without locking every draw. */
    private static final ThreadLocal<Map.Entry<Epoch, Random>> OWN = new ThreadLocal<>();

    /**
     * Stands in for the game's read of its standard or Lua generator: the generator itself on the game thread, and a
     * stream of the thread's own on any other (seeded from the lab's seed and the thread's name), so another thread's
     * draws, whenever they fall, never shift the game thread's. A generator seeded on purpose (a location's) is kept.
     */
    public static Random forThread(Object generator, Random rand) {
        Epoch current = epoch;
        if (current == null) return rand;
        Thread thread = Thread.currentThread();
        Thread game = Clock.gameThread();
        if (game == null || thread == game) return rand;
        String kind = generator.getClass().getName();
        if (!kind.equals("zombie.core.random.RandStandard") && !kind.equals("zombie.core.random.RandLua")) return rand;
        Map.Entry<Epoch, Random> own = OWN.get();
        if (own == null || own.getKey() != current) {
            long h = current.seed();
            for (char c : thread.getName().toCharArray()) h = (h ^ c) * 0x100000001B3L;
            own = Map.entry(current, new Random(h));
            OWN.set(own);
        }
        return own.getValue();
    }

    /** PZSeedGenerator.generateSeed(len): the next seed's bytes with dice on, else null (the game's own entropy). */
    public static byte[] seedBytes(int len) {
        if (!on()) return null;
        byte[] out = new byte[len];
        for (int i = 0; i < len; i += 8) {
            long v = next();
            for (int b = 0; b < 8 && i + b < len; b++) out[i + b] = (byte) (v >>> (8 * b));
        }
        return out;
    }

    /** Stands in for new Random(): a seed of the sequence with dice on. */
    public static long randomSeed() {
        return on() ? next() : ThreadLocalRandom.current().nextLong();
    }

    /** Stands in for Math.random(). */
    public static double mathRandom() {
        return on() ? shared.nextDouble() : Math.random();
    }

    /** Stands in for ThreadLocalRandom.current().nextFloat() (the receiver is dropped). */
    public static float nextFloat() {
        return on() ? shared.nextFloat() : ThreadLocalRandom.current().nextFloat();
    }

    /** Stands in for Collections.shuffle(list). */
    public static void shuffle(List<?> list) {
        if (on()) Collections.shuffle(list, shared);
        else Collections.shuffle(list);
    }

    /**
     * A new seed, live: the sequence starts again from it and the game's own generators (Rand's and Lua's) are made
     * anew from it. On their next draw, existing workers start their own stream from the new epoch too.
     * This does not reset the game state or wait for work already in progress.
     */
    public static void reseed(long s) {
        configure(s);
        for (String name : new String[] {"zombie.core.random.RandStandard", "zombie.core.random.RandLua"}) {
            try {
                Object instance = Class.forName(name).getField("INSTANCE").get(null);
                instance.getClass().getMethod("init").invoke(instance);
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException("could not seed " + name + " anew: " + e, e);
            }
        }
    }
}
