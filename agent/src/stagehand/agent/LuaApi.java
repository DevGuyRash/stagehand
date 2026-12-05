package stagehand.agent;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;

/**
 * The lab's clock as the game's Lua sees it: the global table StagehandClock. Built through the game's own Kahlua
 * classes, found by name at run time, so the agent needs nothing of the game's to build.
 *
 *   StagehandClock.fixed()        whether each frame is one fixed step
 *   StagehandClock.frames()       frames the fixed clock has run
 *   StagehandClock.step()         the step, in game seconds
 *   StagehandClock.gameSeconds()  game seconds the fixed clock has run
 *   StagehandClock.wallSeconds()  wall seconds since its first frame
 *   StagehandClock.rate()         game seconds per wall second asked for last (0: as fast as the machine allows)
 *   StagehandClock.setRate(r)     ask for another rate, taken up at the next frame; returns it
 *
 * and the lab's dice, the global table StagehandDice:
 *
 *   StagehandDice.on()            whether the game's chance comes from the lab's seed
 *   StagehandDice.seed()          the seed (a string: it may not fit a Lua number)
 *   StagehandDice.reseed(n)       start the game's chance again from seed n (a whole number); returns the seed
 */
public final class LuaApi {
    private LuaApi() {}

    interface Body {
        Object call(Object[] args);
    }

    public static void install() {
        try {
            ClassLoader loader = Thread.currentThread().getContextClassLoader();
            if (loader == null) loader = ClassLoader.getSystemClassLoader();
            Class<?> manager = Class.forName("zombie.Lua.LuaManager", false, loader);
            Object env = manager.getField("env").get(null);
            Object platform = manager.getField("platform").get(null);
            if (env == null || platform == null) return;
            Class<?> function = Class.forName("se.krka.kahlua.vm.JavaFunction", false, loader);
            Class<?> frameType = Class.forName("se.krka.kahlua.vm.LuaCallFrame", false, loader);
            Method newTable = platform.getClass().getMethod("newTable");
            Method rawset = newTable.invoke(platform).getClass().getMethod("rawset", Object.class, Object.class);
            Method get = frameType.getMethod("get", int.class);
            Method push = frameType.getMethod("push", Object.class);
            Body[] clock = {
                a -> Clock.fixed(),
                a -> (double) Clock.frames(),
                a -> Clock.stepSeconds(),
                a -> Clock.gameSeconds(),
                a -> Clock.wallSeconds(),
                a -> Clock.askedRate(),
                a -> {
                    if (a.length < 1 || !(a[0] instanceof Double r)) throw new IllegalArgumentException("setRate takes a number");
                    Clock.setRate(r);
                    return Clock.askedRate();
                },
            };
            String[] clockNames = {"fixed", "frames", "step", "gameSeconds", "wallSeconds", "rate", "setRate"};
            Body[] dice = {
                a -> Dice.on(),
                a -> Long.toUnsignedString(Dice.seed()),
                a -> {
                    if (a.length < 1 || !(a[0] instanceof Double n) || n != Math.floor(n) || n < 0) {
                        throw new IllegalArgumentException("reseed takes a whole number");
                    }
                    Dice.reseed(n.longValue());
                    return Long.toUnsignedString(Dice.seed());
                },
            };
            String[] diceNames = {"on", "seed", "reseed"};
            Object[][] tables = {{"StagehandClock", clock, clockNames}, {"StagehandDice", dice, diceNames}};
            for (Object[] spec : tables) {
                Object table = newTable.invoke(platform);
                Body[] bodies = (Body[]) spec[1];
                String[] names = (String[]) spec[2];
                for (int i = 0; i < names.length; i++) {
                    Body body = bodies[i];
                    String label = spec[0] + " function";
                    InvocationHandler handler = (proxy, method, args) -> {
                        if (method.getName().equals("call") && args != null && args.length == 2) {
                            Object frame = args[0];
                            int n = (Integer) args[1];
                            Object[] values = new Object[n];
                            for (int k = 0; k < n; k++) values[k] = get.invoke(frame, k);
                            Object result = body.call(values);
                            push.invoke(frame, result);
                            return 1;
                        }
                        return switch (method.getName()) {
                            case "toString" -> label;
                            case "hashCode" -> System.identityHashCode(proxy);
                            case "equals" -> proxy == args[0];
                            default -> throw new UnsupportedOperationException(method.getName());
                        };
                    };
                    rawset.invoke(table, names[i], Proxy.newProxyInstance(loader, new Class<?>[] {function}, handler));
                }
                rawset.invoke(env, spec[0], table);
            }
        } catch (Throwable t) {
            Agent.say("could not give Lua the lab's clock: " + t);
        }
    }
}
