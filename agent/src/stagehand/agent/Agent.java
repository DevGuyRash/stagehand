package stagehand.agent;

import java.lang.classfile.ClassFile;
import java.lang.classfile.ClassModel;
import java.lang.classfile.ClassTransform;
import java.lang.classfile.CodeBuilder;
import java.lang.classfile.CodeElement;
import java.lang.classfile.CodeModel;
import java.lang.classfile.CodeTransform;
import java.lang.classfile.Label;
import java.lang.classfile.MethodModel;
import java.lang.classfile.Opcode;
import java.lang.classfile.instruction.InvokeInstruction;
import java.lang.classfile.instruction.ReturnInstruction;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.AccessFlag;
import java.security.ProtectionDomain;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Predicate;
import java.util.regex.Pattern;

/**
 * stagehand's lab-only agent: loaded into a disposable lab game with -javaagent, never shipped and never put into the
 * user's own game. With the fixed clock it fits the stock game to the lab:
 *
 * - its frame timing (FPSTracking, and the game thread's loop in GameWindow) reads the lab's clock, one fixed step a
 *   frame, and its loop runs one frame each pass at the frame rate the game's code assumes (PerformanceSettings);
 * - its gameplay's reads of the wall clock read game time (the packages in GAMEPLAY, on every thread), so a
 *   cooldown, a timeout or a throttle lasts the same game time at any speed;
 * - with dice, its chance comes from the lab's seed ({@link Dice}), its own generators' and Kahlua's alike;
 * - its worker threads (paths, lighting, chunk streaming, regions) keep in step with the fixed clock ({@link Lockstep});
 * - with no display, its loading screen's "click to start" is answered where the game reads it, on the game thread,
 *   and its OpenGL calls that only write pixels nobody sees (clears, draws, copies between framebuffers) are dropped,
 *   while every draw command of the game's own still runs;
 *
 * and in any lab game it gives the game's Lua the lab's clock. Every change to the frame timing is checked first
 * against the code it expects; code not as expected is left as the game has it, the fixed clock is turned off, and
 * the console says so ("STAGEHAND agent refused"), which the lab treats as the session failing.
 *
 * Options (comma-separated): clock=fixed|wall, rate=R (game seconds per wall second; 0 for as fast as the machine
 * allows; default 0), display=none (the game was started by Headless, with no display), dice=N (the seed of the game's
 * chance, an unsigned 64-bit number).
 */
public final class Agent {
    static final ClassDesc CLOCK = ClassDesc.of("stagehand.agent.Clock");
    static final ClassDesc LUA = ClassDesc.of("stagehand.agent.LuaApi");
    static final MethodTypeDesc LONG = MethodTypeDesc.of(ConstantDescs.CD_long);
    static final MethodTypeDesc INT = MethodTypeDesc.of(ConstantDescs.CD_int);
    static final MethodTypeDesc VOID = MethodTypeDesc.of(ConstantDescs.CD_void);
    static final MethodTypeDesc BOOL_BOOL = MethodTypeDesc.of(ConstantDescs.CD_boolean, ConstantDescs.CD_boolean);

    /** The game's own frame timing: each method (name and descriptor) and how many times it reads System.nanoTime(). */
    static final Map<String, Map<String, Integer>> FRAME_CLOCK = Map.of(
        "zombie/FPSTracking", Map.of("init()V", 1, "frameStep()J", 1),
        "zombie/GameWindow", Map.of("mainThreadStart()V", 1, "mainThreadStep()V", 1));

    /**
     * One call in a worker thread's loop, and the lab's stand-in for it (in Lockstep or Clock, static), or AROUND: the
     * call is kept and counts as the worker waiting (Lockstep.idleBegin and idleEnd about it).
     */
    record Site(String method, String owner, String name, String type, String with, String withType, int count) {}

    static Site nanos(String method, int count) {
        return new Site(method, "java/lang/System", "nanoTime", "()J", "Clock.nanoTime", "()J", count);
    }

    static Site sleeps(String method, int count) {
        return new Site(method, "java/lang/Thread", "sleep", "(J)V", "Lockstep.sleep", "(J)V", count);
    }

    static final String AROUND = "around";

    static final List<Site> PATH_SYNC = List.of(nanos("<init>()V", 1), nanos("begin()V", 1), nanos("endFrame()V", 3),
        sleeps("endFrame()V", 1));

    static final List<Site> PATH_THREAD = List.of(
        new Site("runInner()V", "java/lang/Object", "wait", "()V", "Lockstep.idleWait", "(Ljava/lang/Object;)V", 1),
        new Site("wake()V", "java/lang/Object", "notify", "()V", "Lockstep.wake", "(Ljava/lang/Object;)V", 1));

    /**
     * The game's worker threads, each call that paces them or waits for work: the pathfinders' 50 ms cycle and their
     * wait for requests, lighting's cadence and its wait for the game thread to take a result, chunk streaming's and
     * the region worker's polls. With the fixed clock they keep in step with it ({@link Lockstep}).
     */
    static final Map<String, List<Site>> WORKERS = Map.of(
        "zombie/pathfind/Sync", PATH_SYNC,
        "zombie/pathfind/nativeCode/PathfindNativeThread$Sync", PATH_SYNC,
        "zombie/pathfind/PolygonalMap2$PMThread", PATH_THREAD,
        "zombie/pathfind/nativeCode/PathfindNativeThread", PATH_THREAD,
        "zombie/iso/LightingThread", List.of(
            new Site("runInner()V", "org/lwjglx/opengl/Display", "sync", "(I)V", "Lockstep.sync", "(I)V", 1),
            nanos("runInner()V", 1),
            new Site("runInner()V", "java/lang/Thread", "sleep", "(J)V", "Lockstep.idleSleep", "(J)V", 1)),
        // Its saves of the players' and vehicles' databases (a commit to disk) are not the world's: frames do not wait
        // for them, as in the stock game.
        "zombie/iso/WorldStreamer", List.of(sleeps("threadLoop()V", 4),
            new Site("threadLoop()V", "zombie/savefile/PlayerDB", "updateWorldStreamer", "()V", AROUND, "", 1),
            new Site("threadLoop()V", "zombie/vehicles/VehiclesDB2", "updateWorldStreamer", "()V", AROUND, "", 1)),
        "zombie/iso/areas/isoregion/IsoRegionWorker", List.of(sleeps("thread_main_loop()V", 2),
            sleeps("thread_run_batched_jobs()V", 1)),
        // A worker that hands the game thread a task and waits for it (chunk saving does) is waiting, not at work.
        "zombie/MainThread", List.of(new Site("invokeOnMainThread(Ljava/lang/Runnable;)V", "zombie/MainThreadQueueItem",
            "waitUntilFinished", "(Ljava/util/function/BooleanSupplier;)V", AROUND, "", 1)));

    /** Where the game keeps the frame rate its code assumes, read as a static int. */
    static final String SETTINGS = "zombie/core/PerformanceSettings";

    /**
     * The game's gameplay: on the game thread its reads of System.currentTimeMillis() are game time. AI states,
     * characters, the world and its objects, the populations, vehicles and their physics, items and their transfers,
     * world sounds, and the engine's own throttles (UpdateLimit, UpdateTimer) that pace them.
     */
    static final List<String> GAMEPLAY = List.of(
        "zombie/ai/", "zombie/characters/", "zombie/iso/", "zombie/popman/", "zombie/vehicles/", "zombie/inventory/",
        "zombie/audio/", "zombie/randomizedWorld/", "zombie/core/physics/", "zombie/core/utils/UpdateLimit",
        "zombie/core/utils/UpdateTimer", "zombie/core/Transaction", "zombie/core/ImportantArea",
        "zombie/VirtualZombieManager", "zombie/MapCollisionData", "zombie/AmbientSoundManager", "zombie/SoundManager",
        "zombie/WorldSoundManager");

    /** The loading screen's check for its "click to start" (one read of the mouse's first button). */
    static final String LOADING = "zombie/gameStates/GameLoadingState";

    /** The Lua functions mods time things with: game time too. */
    static final String LUA_GLOBALS = "zombie/Lua/LuaManager$GlobalObject";
    static final Set<String> LUA_CLOCKS = Set.of("getTimestamp", "getTimestampMs", "getTimeInMillis");

    /** OpenGL's classes in LWJGL, whose static functions the game calls. */
    static final Pattern OPENGL = Pattern.compile("org/lwjgl/opengl/GL\\d+C?");

    /**
     * The OpenGL functions that only write pixels: clears of framebuffers and textures, draws, and copies between
     * framebuffers. Not the ones that set state (glClearColor, glDrawBuffers).
     */
    static final Pattern PIXEL_WRITES = Pattern.compile(
        "gl(Clear|ClearBuffer[a-z]+|ClearTex(Sub)?Image|Draw(Arrays|Elements|RangeElements)\\w*|MultiDraw\\w+|BlitFramebuffer)");

    /**
     * Where the game writes the frame's pixels most: its draw commands' clears, a framebuffer's as it starts drawing,
     * the sprites' draws and the models'.
     */
    static final List<String> PIXEL_WRITERS = List.of("zombie/IndieGL", "zombie/core/textures/TextureFBO",
        "zombie/core/SpriteRenderer$RingBuffer", "zombie/core/skinnedmodel/model/VertexBufferObject");

    private Agent() {}

    static void say(String line) {
        System.out.println("STAGEHAND agent " + line);
    }

    public static void premain(String args, Instrumentation inst) {
        boolean fixed = false;
        boolean headless = false;
        boolean dice = false;
        double rate = 0;
        if (args != null && !args.isBlank()) {
            for (String part : args.split(",")) {
                String[] kv = part.split("=", 2);
                String key = kv[0].trim();
                String value = kv.length == 2 ? kv[1].trim() : "";
                switch (key) {
                    case "clock" -> {
                        if (!value.equals("fixed") && !value.equals("wall")) throw new IllegalArgumentException("clock is fixed or wall, not " + value);
                        fixed = value.equals("fixed");
                    }
                    case "rate" -> rate = Double.parseDouble(value);
                    case "display" -> {
                        if (!value.equals("none")) throw new IllegalArgumentException("display is none, not " + value);
                        headless = true;
                    }
                    case "dice" -> {
                        Dice.configure(Long.parseUnsignedLong(value));
                        dice = true;
                    }
                    default -> throw new IllegalArgumentException("unknown stagehand agent option " + key);
                }
            }
        }
        Clock.configure(fixed, rate);
        say("clock=" + (fixed ? "fixed" : "wall") + " step_ns=" + Clock.STEP_NANOS + " rate=" + rate + (headless ? " display=none" : "")
            + (dice ? " dice=" + Long.toUnsignedString(Dice.seed()) : ""));
        inst.addTransformer(new Fitter(fixed, headless, dice));
    }

    static boolean gameplay(String name) {
        return GAMEPLAY.stream().anyMatch(name::startsWith);
    }

    static final class Fitter implements ClassFileTransformer {
        private final boolean fixed;
        private final boolean headless;
        private final boolean dice;

        Fitter(boolean fixed, boolean headless, boolean dice) {
            this.fixed = fixed;
            this.headless = headless;
            this.dice = dice;
        }

        @Override
        public byte[] transform(ClassLoader loader, String name, Class<?> redefining, ProtectionDomain domain, byte[] bytes) {
            if (name == null) return null;
            try {
                return fit(name, bytes, fixed, headless, dice);
            } catch (Throwable t) {
                if (fixed) Clock.turnOff();
                say("refused " + name + ": " + t + (fixed ? "; the fixed clock is off" : ""));
                return null;
            }
        }
    }

    /** The class as the lab runs it, or null to leave it as the game has it; throws where its code is not as expected. */
    static byte[] fit(String name, byte[] bytes, boolean fixed, boolean headless, boolean dice) {
        if (dice && name.startsWith(KAHLUA)) return rollDice(name, bytes);
        if (!name.startsWith("zombie/")) return null;
        byte[] out = fitClock(name, bytes, fixed, headless);
        if (dice) {
            byte[] rolled = rollDice(name, out == null ? bytes : out);
            if (rolled != null) out = rolled;
        }
        if (fixed && WORKERS.containsKey(name)) out = lockstep(name, out == null ? bytes : out);
        if (!headless) return out;
        byte[] unseen;
        try {
            unseen = skipPixels(name, out == null ? bytes : out);
        } catch (RuntimeException e) {
            // Its pixels only cost time, so a class they cannot be taken from keeps them (Check fails on it).
            say("kept the pixels of " + name + ": " + e);
            return out;
        }
        return unseen == null ? out : unseen;
    }

    static byte[] fitClock(String name, byte[] bytes, boolean fixed, boolean headless) {
        if (name.equals("zombie/Lua/LuaManager")) return fitLua(bytes);
        if (headless && name.equals(LOADING)) return answerLoadingClick(bytes);
        if (!fixed) return null;
        if (FRAME_CLOCK.containsKey(name)) return fitFrameClock(name, bytes);
        if (name.equals(SETTINGS)) return pinFrameRate(bytes);
        if (name.equals(LUA_GLOBALS)) return toGameTime(name, bytes, m -> LUA_CLOCKS.contains(m.methodName().stringValue()));
        if (gameplay(name)) return toGameTime(name, bytes, m -> true);
        return null;
    }

    static boolean calls(CodeElement e, String owner, String name, String descriptor) {
        return e instanceof InvokeInstruction i && i.owner().asInternalName().equals(owner) && i.name().equalsString(name)
            && i.type().equalsString(descriptor);
    }

    static boolean isNanoTime(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKESTATIC && calls(e, "java/lang/System", "nanoTime", "()J");
    }

    static boolean isMillis(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKESTATIC
            && calls(e, "java/lang/System", "currentTimeMillis", "()J");
    }

    static boolean isUncappedCheck(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKEVIRTUAL
            && calls(e, SETTINGS, "isFramerateUncapped", "()Z");
    }

    static String key(MethodModel m) {
        return m.methodName().stringValue() + m.methodType().stringValue();
    }

    static CodeModel codeOf(ClassModel model, String key) {
        MethodModel method = model.methods().stream().filter(m -> key(m).equals(key)).findFirst()
            .orElseThrow(() -> new IllegalStateException("no method " + key));
        return method.code().orElseThrow(() -> new IllegalStateException(key + " has no code"));
    }

    /** Counts each expected method's clock reads (and the loop's frame-rate check) before changing anything. */
    static byte[] fitFrameClock(String name, byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        Map<String, Integer> expected = FRAME_CLOCK.get(name);
        for (Map.Entry<String, Integer> want : expected.entrySet()) {
            long reads = codeOf(model, want.getKey()).elementStream().filter(Agent::isNanoTime).count();
            if (reads != want.getValue()) {
                throw new IllegalStateException(want.getKey() + " reads the clock " + reads + " times, not " + want.getValue());
            }
        }
        boolean loop = name.equals("zombie/GameWindow");
        if (loop) {
            long checks = codeOf(model, "mainThreadStep()V").elementStream().filter(Agent::isUncappedCheck).count();
            if (checks != 1) throw new IllegalStateException("mainThreadStep()V asks whether frames are uncapped " + checks + " times, not 1");
        }
        ClassTransform ct = ClassTransform.transformingMethods(
            m -> expected.containsKey(key(m)),
            (mb, me) -> {
                if (me instanceof CodeModel code) {
                    boolean pass = loop && key(code.parent().orElseThrow()).equals("mainThreadStep()V");
                    mb.transformCode(code, new CodeTransform() {
                        @Override
                        public void atStart(CodeBuilder cob) {
                            if (pass) cob.invokestatic(CLOCK, "frame", VOID);
                        }

                        @Override
                        public void accept(CodeBuilder cob, CodeElement ce) {
                            if (isNanoTime(ce)) {
                                cob.invokestatic(CLOCK, "nanoTime", LONG);
                            } else if (pass && isUncappedCheck(ce)) {
                                cob.with(ce);
                                cob.invokestatic(CLOCK, "uncapped", BOOL_BOOL);
                            } else {
                                cob.with(ce);
                            }
                        }
                    });
                } else {
                    mb.with(me);
                }
            });
        byte[] out = cf.transformClass(model, ct);
        say("fitted " + name + " to the fixed clock");
        return out;
    }

    /** PerformanceSettings.getLockFPS() answers the fixed clock's frame rate while it runs. */
    static byte[] pinFrameRate(byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        MethodModel method = model.methods().stream().filter(m -> key(m).equals("getLockFPS()I")).findFirst()
            .orElseThrow(() -> new IllegalStateException("no method getLockFPS()I"));
        if (!method.flags().has(AccessFlag.STATIC)) throw new IllegalStateException("getLockFPS()I is not static");
        ClassTransform ct = ClassTransform.transformingMethodBodies(
            m -> key(m).equals("getLockFPS()I"),
            new CodeTransform() {
                @Override
                public void atStart(CodeBuilder cob) {
                    Label own = cob.newLabel();
                    cob.invokestatic(CLOCK, "lockFps", INT);
                    cob.dup();
                    cob.ifeq(own);
                    cob.ireturn();
                    cob.labelBinding(own);
                    cob.pop();
                }

                @Override
                public void accept(CodeBuilder cob, CodeElement ce) {
                    cob.with(ce);
                }
            });
        byte[] out = cf.transformClass(model, ct);
        say("fitted " + SETTINGS + " to the fixed clock's frame rate");
        return out;
    }

    static boolean matches(CodeElement e, Site s) {
        return calls(e, s.owner(), s.name(), s.type());
    }

    /** A worker's pacing and waits become the lab's ({@link Lockstep}), each call counted first. */
    static byte[] lockstep(String name, byte[] bytes) {
        List<Site> sites = WORKERS.get(name);
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        for (Site s : sites) {
            long n = codeOf(model, s.method()).elementStream().filter(e -> matches(e, s)).count();
            if (n != s.count()) {
                throw new IllegalStateException(s.method() + " calls " + s.owner() + "." + s.name() + " " + n + " times, not " + s.count());
            }
        }
        ClassTransform ct = ClassTransform.transformingMethods(
            m -> sites.stream().anyMatch(s -> s.method().equals(key(m))),
            (mb, me) -> {
                if (me instanceof CodeModel code) {
                    String k = key(code.parent().orElseThrow());
                    List<Site> here = sites.stream().filter(s -> s.method().equals(k)).toList();
                    mb.transformCode(code, (cob, ce) -> {
                        Site s = here.stream().filter(x -> matches(ce, x)).findFirst().orElse(null);
                        if (s == null) {
                            cob.with(ce);
                        } else if (s.with().equals(AROUND)) {
                            ClassDesc lockstep = ClassDesc.of("stagehand.agent.Lockstep");
                            cob.invokestatic(lockstep, "idleBegin", VOID);
                            cob.with(ce);
                            cob.invokestatic(lockstep, "idleEnd", VOID);
                        } else {
                            String[] with = s.with().split("\\.");
                            cob.invokestatic(ClassDesc.of("stagehand.agent." + with[0]), with[1], MethodTypeDesc.ofDescriptor(s.withType()));
                        }
                    });
                } else {
                    mb.with(me);
                }
            });
        byte[] out = cf.transformClass(model, ct);
        say("in step with the fixed clock: " + name);
        return out;
    }

    /** Where the game seeds its generators from entropy, and the Lua interpreter's classes (which roll their own). */
    static final String SEEDS = "zombie/core/random/PZSeedGenerator";
    /** The game's generators' base class, whose Next methods read the generator (five times). */
    static final String GENERATORS = "zombie/core/random/RandAbstract";
    static final String KAHLUA = "se/krka/kahlua/";
    static final ClassDesc DICE = ClassDesc.of("stagehand.agent.Dice");

    static boolean newRandom(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKESPECIAL && calls(e, "java/util/Random", "<init>", "()V");
    }

    static boolean rolls(CodeElement e) {
        return newRandom(e) || calls(e, "java/lang/Math", "random", "()D")
            || calls(e, "java/util/concurrent/ThreadLocalRandom", "nextFloat", "()F")
            || calls(e, "java/util/Collections", "shuffle", "(Ljava/util/List;)V");
    }

    static boolean readsGenerator(CodeElement e) {
        return e instanceof java.lang.classfile.instruction.FieldInstruction f && f.opcode() == Opcode.GETFIELD
            && f.owner().asInternalName().equals(GENERATORS) && f.name().equalsString("rand");
    }

    /** How many of the class's calls roll their own chance. */
    static long rollsIn(ClassModel model) {
        return model.methods().stream().flatMap(m -> m.code().stream())
            .mapToLong(c -> c.elementStream().filter(Agent::rolls).count()).sum();
    }

    /**
     * The game's chance from the lab's seed ({@link Dice}): PZSeedGenerator.generateSeed answers the seed's bytes, and
     * every new Random(), Math.random(), ThreadLocalRandom's nextFloat() and Collections.shuffle(list) draws from it.
     */
    static byte[] rollDice(String name, byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        boolean seeds = name.equals(SEEDS);
        if (seeds) codeOf(model, "generateSeed(I)[B");
        boolean generators = name.equals(GENERATORS);
        if (generators) {
            long reads = model.methods().stream().flatMap(m -> m.code().stream())
                .mapToLong(c -> c.elementStream().filter(Agent::readsGenerator).count()).sum();
            if (reads != 5) throw new IllegalStateException(GENERATORS + " reads its generator " + reads + " times, not 5");
        }
        long rolls = rollsIn(model);
        if (!seeds && !generators && rolls == 0) return null;
        MethodTypeDesc seedBytes = MethodTypeDesc.of(ConstantDescs.CD_byte.arrayType(), ConstantDescs.CD_int);
        ClassTransform ct = ClassTransform.transformingMethods(m -> true, (mb, me) -> {
            if (!(me instanceof CodeModel code)) {
                mb.with(me);
                return;
            }
            boolean generate = seeds && key(code.parent().orElseThrow()).equals("generateSeed(I)[B");
            mb.transformCode(code, new CodeTransform() {
                @Override
                public void atStart(CodeBuilder cob) {
                    if (!generate) return;
                    Label own = cob.newLabel();
                    cob.iload(1);
                    cob.invokestatic(DICE, "seedBytes", seedBytes);
                    cob.dup();
                    cob.ifnull(own);
                    cob.areturn();
                    cob.labelBinding(own);
                    cob.pop();
                }

                @Override
                public void accept(CodeBuilder cob, CodeElement ce) {
                    if (generators && readsGenerator(ce)) {
                        ClassDesc random = ClassDesc.of("java.util.Random");
                        cob.dup();
                        cob.with(ce);
                        cob.invokestatic(DICE, "forThread", MethodTypeDesc.of(random, ConstantDescs.CD_Object, random));
                    } else if (newRandom(ce)) {
                        cob.invokestatic(DICE, "randomSeed", LONG);
                        cob.invokespecial(ClassDesc.of("java.util.Random"), "<init>", MethodTypeDesc.of(ConstantDescs.CD_void, ConstantDescs.CD_long));
                    } else if (calls(ce, "java/lang/Math", "random", "()D")) {
                        cob.invokestatic(DICE, "mathRandom", MethodTypeDesc.of(ConstantDescs.CD_double));
                    } else if (calls(ce, "java/util/concurrent/ThreadLocalRandom", "nextFloat", "()F")) {
                        cob.pop();
                        cob.invokestatic(DICE, "nextFloat", MethodTypeDesc.of(ConstantDescs.CD_float));
                    } else if (calls(ce, "java/util/Collections", "shuffle", "(Ljava/util/List;)V")) {
                        cob.invokestatic(DICE, "shuffle", MethodTypeDesc.of(ConstantDescs.CD_void, ClassDesc.of("java.util.List")));
                    } else {
                        cob.with(ce);
                    }
                }
            });
        });
        byte[] out = cf.transformClass(model, ct);
        say("dice for " + name + (seeds ? " (its seeds)" : "") + (generators ? " (a stream per thread)" : "") + (rolls > 0 ? " (" + rolls + (rolls == 1 ? " roll)" : " rolls)") : ""));
        return out;
    }

    /** Every read of System.currentTimeMillis() in the chosen methods becomes Clock.gameMillis(). */
    static byte[] toGameTime(String name, byte[] bytes, Predicate<MethodModel> methods) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        long reads = model.methods().stream().filter(methods).flatMap(m -> m.code().stream())
            .mapToLong(c -> c.elementStream().filter(Agent::isMillis).count()).sum();
        if (reads == 0) return null;
        ClassTransform ct = ClassTransform.transformingMethodBodies(methods, (cob, ce) -> {
            if (isMillis(ce)) cob.invokestatic(CLOCK, "gameMillis", LONG);
            else cob.with(ce);
        });
        byte[] out = cf.transformClass(model, ct);
        say("game time for " + name + " (" + reads + (reads == 1 ? " read)" : " reads)"));
        return out;
    }

    static boolean isButtonCheck(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKESTATIC && calls(e, "zombie/input/Mouse", "isButtonDown", "(I)Z");
    }

    /** The loading screen's one mouse check answers "pressed" too while the game runs with no display. */
    static byte[] answerLoadingClick(byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        long checks = codeOf(model, "update()Lzombie/gameStates/GameStateMachine$StateAction;").elementStream()
            .filter(Agent::isButtonCheck).count();
        if (checks != 1) throw new IllegalStateException("the loading screen reads the mouse " + checks + " times, not 1");
        ClassTransform ct = ClassTransform.transformingMethodBodies(
            m -> key(m).equals("update()Lzombie/gameStates/GameStateMachine$StateAction;"),
            (cob, ce) -> {
                cob.with(ce);
                if (isButtonCheck(ce)) cob.invokestatic(ClassDesc.of("stagehand.agent.Headless"), "click", BOOL_BOOL);
            });
        byte[] out = cf.transformClass(model, ct);
        say("fitted " + LOADING + " to answer its click with no display");
        return out;
    }

    static boolean writesPixels(CodeElement e) {
        return e instanceof InvokeInstruction i && i.opcode() == Opcode.INVOKESTATIC
            && OPENGL.matcher(i.owner().asInternalName()).matches() && PIXEL_WRITES.matcher(i.name().stringValue()).matches()
            && i.typeSymbol().returnType().equals(ConstantDescs.CD_void);
    }

    /** How many of the class's calls only write pixels. */
    static long pixelWrites(ClassModel model) {
        return model.methods().stream().flatMap(m -> m.code().stream())
            .mapToLong(c -> c.elementStream().filter(Agent::writesPixels).count()).sum();
    }

    /**
     * With no display nobody sees a pixel, so the game's calls that only write pixels (clears, draws, copies between
     * framebuffers, which software OpenGL pays for pixel by pixel) are dropped: each call's arguments are popped
     * instead. Every draw command of the game's own still runs, and its buffers are still filled and bound, so all the
     * render thread's bookkeeping (chunk FBOs handed back, drawers released, models and atlases marked ready) is the
     * game's own; only pixels differ. What its play reads back from textures (the puddles' height map, the masks it
     * makes of textures) comes from image files nothing here writes, and it has no occlusion queries or transform
     * feedback; it reads drawn pixels only for pictures (screenshots, saved textures, a save's thumbnail), which then
     * show nothing true.
     */
    static byte[] skipPixels(String name, byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        long writes = pixelWrites(model);
        if (writes == 0) return null;
        ClassTransform ct = ClassTransform.transformingMethodBodies((cob, ce) -> {
            if (!writesPixels(ce)) {
                cob.with(ce);
                return;
            }
            List<ClassDesc> args = ((InvokeInstruction) ce).typeSymbol().parameterList();
            for (int k = args.size() - 1; k >= 0; k--) {
                ClassDesc arg = args.get(k);
                if (arg.equals(ConstantDescs.CD_long) || arg.equals(ConstantDescs.CD_double)) cob.pop2();
                else cob.pop();
            }
        });
        byte[] out = cf.transformClass(model, ct);
        say("no pixels from " + name + " (" + writes + (writes == 1 ? " call)" : " calls)"));
        return out;
    }

    /** Puts the lab's Lua functions back every time the game builds its Lua (LuaManager.init). */
    static byte[] fitLua(byte[] bytes) {
        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(bytes);
        codeOf(model, "init()V");
        ClassTransform ct = ClassTransform.transformingMethodBodies(
            m -> key(m).equals("init()V"),
            (cob, ce) -> {
                if (ce instanceof ReturnInstruction) cob.invokestatic(LUA, "install", VOID);
                cob.with(ce);
            });
        byte[] out = cf.transformClass(model, ct);
        say("fitted zombie/Lua/LuaManager to give Lua the lab's clock");
        return out;
    }
}
