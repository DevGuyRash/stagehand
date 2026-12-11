package stagehand.agent;

import java.util.Arrays;
import java.util.HexFormat;
import java.util.Random;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import zombie.core.random.RandLua;
import zombie.core.random.RandStandard;

/** Exercise the real Dice class in one JVM. The game's boundary classes are deliberately only stand-ins. */
public final class DiceEpochTest {
    private static final Random NATIVE = new Random(49L);
    private static final Object OTHER = new Object();
    private static final int[] STREAM_A = {-2032160344, 811340983, 2067506632, -988664156};
    private static final int[] STREAM_B = {293774111, -857833947, -9596665, -999802648};

    private DiceEpochTest() {}

    private static void require(boolean value, String reason) {
        if (!value) throw new AssertionError(reason);
    }

    private static void expect(ExecutorService executor, Thread worker, int[] expected, String transition) throws Exception {
        int[] actual = executor.submit(() -> {
            require(Thread.currentThread() == worker, "must reuse the actual thread, not just its name");
            int[] draws = new int[expected.length];
            for (int i = 0; i < draws.length; i++) {
                Random standard = Dice.forThread(RandStandard.INSTANCE, NATIVE);
                Random lua = Dice.forThread(RandLua.INSTANCE, NATIVE);
                require(standard != NATIVE && standard == lua, "standard and Lua use the same worker stream");
                require(Dice.forThread(OTHER, NATIVE) == NATIVE, "unselected generator is still the game's");
                draws[i] = (i % 2 == 0 ? standard : lua).nextInt();
            }
            return draws;
        }).get(5, TimeUnit.SECONDS);
        require(Arrays.equals(expected, actual), transition + ": expected " + Arrays.toString(expected) + ", got " + Arrays.toString(actual));
    }

    // Independent SplitMix64 and Java Random calculations: configure takes SplitMix word 1 for the
    // shared helper, and new constructors/byte seeds get subsequent words in call order.
    private static void expectProcessStreams(long seed, long firstDrawBits, long constructorSeed, String seedBytes) {
        Dice.reseed(seed);
        require(Double.doubleToRawLongBits(Dice.mathRandom()) == firstDrawBits, "shared stream did not restart for " + seed);
        require(Dice.randomSeed() == constructorSeed, "constructor seed sequence did not restart for " + seed);
        require(HexFormat.of().formatHex(Dice.seedBytes(8)).equals(seedBytes), "next seed bytes differ for " + seed);
    }

    private static void initializations(int expected) {
        require(RandStandard.INSTANCE.inits == expected, "standard init calls changed");
        require(RandLua.INSTANCE.inits == expected, "Lua init calls changed");
    }

    public static void main(String[] args) throws Exception {
        require(!Dice.on(), "dice starts disabled");
        try (ExecutorService executor = Executors.newSingleThreadExecutor(task -> new Thread(task, "stagehand-dice-worker"))) {
            Thread worker = executor.submit(Thread::currentThread).get(5, TimeUnit.SECONDS);
            require(
                executor.submit(() -> Dice.forThread(RandStandard.INSTANCE, NATIVE)).get(5, TimeUnit.SECONDS) == NATIVE,
                "disabled dice leaves the worker on the game's generator"
            );
            Dice.configure(9001L);
            require(Dice.on() && Dice.seed() == 9001L, "configure reports the requested seed");
            require(
                executor.submit(() -> Dice.forThread(RandStandard.INSTANCE, NATIVE)).get(5, TimeUnit.SECONDS) == NATIVE,
                "no game thread yet leaves the game's generator unmodified"
            );
            Clock.game = Thread.currentThread();
            require(Dice.forThread(RandLua.INSTANCE, NATIVE) == NATIVE, "game thread still uses its passed generator");
            initializations(0);

            expect(executor, worker, STREAM_A, "initial configure");
            Dice.reseed(9001L);
            initializations(1);
            expect(executor, worker, STREAM_A, "reseed with the same numeric seed");
            Dice.configure(9001L);
            initializations(1);
            expect(executor, worker, STREAM_A, "configure with the same numeric seed");
            Dice.reseed(9002L);
            initializations(2);
            expect(executor, worker, STREAM_B, "reseed with a different seed");
            Dice.reseed(9002L);
            initializations(3);
            expect(executor, worker, STREAM_B, "reseed again after drawing on the same worker");
            expectProcessStreams(9001L, 0x3fef5b1ae26dcb3bL, 0x78192537f0dceed7L, "04c001a1da87ebea");
            expectProcessStreams(9001L, 0x3fef5b1ae26dcb3bL, 0x78192537f0dceed7L, "04c001a1da87ebea");
            expectProcessStreams(9002L, 0x3fd8f71e37fd0c56L, 0x10a9b6b1ff8e5f8dL, "ffb4bb8cab5ec950");
            expectProcessStreams(9001L, 0x3fef5b1ae26dcb3bL, 0x78192537f0dceed7L, "04c001a1da87ebea");
            System.out.println("ordered dice process streams verified");
            require(Dice.forThread(RandStandard.INSTANCE, NATIVE) == NATIVE, "game thread pass-through after reseed");
        }
        System.out.println("same-worker dice epoch verified");
    }
}
