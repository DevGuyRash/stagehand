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
            Object table = newTable.invoke(platform);
            Method rawset = table.getClass().getMethod("rawset", Object.class, Object.class);
            Method get = frameType.getMethod("get", int.class);
            Method push = frameType.getMethod("push", Object.class);
            Body[] bodies = {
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
            String[] names = {"fixed", "frames", "step", "gameSeconds", "wallSeconds", "rate", "setRate"};
            for (int i = 0; i < names.length; i++) {
                Body body = bodies[i];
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
                        case "toString" -> "StagehandClock function";
                        case "hashCode" -> System.identityHashCode(proxy);
                        case "equals" -> proxy == args[0];
                        default -> throw new UnsupportedOperationException(method.getName());
                    };
                };
                rawset.invoke(table, names[i], Proxy.newProxyInstance(loader, new Class<?>[] {function}, handler));
            }
            rawset.invoke(env, "StagehandClock", table);
        } catch (Throwable t) {
            Agent.say("could not give Lua the lab's clock: " + t);
        }
    }
}
