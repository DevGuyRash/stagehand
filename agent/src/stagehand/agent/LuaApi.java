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
        Object call(Object[] args) throws ReflectiveOperationException;
    }

    private static Class<?> checked(ClassLoader loader, String name, String expected) throws Exception {
        Class<?> type = Class.forName(name, false, loader);
        try (var stream = type.getResourceAsStream(type.getSimpleName() + ".class")) {
            var digest = java.security.MessageDigest.getInstance("SHA-256");
            String hash = java.util.HexFormat.of().formatHex(digest.digest(stream.readAllBytes()));
            if (!hash.equals(expected)) throw new IllegalStateException("unverified " + name + " " + hash);
        }
        return type;
    }

    private static int tile(Object arg) {
        if (!(arg instanceof Double n) || n != Math.floor(n) || Math.abs(n) > Integer.MAX_VALUE) {
            throw new IllegalArgumentException("expected a tile coordinate");
        }
        return n.intValue();
    }

    private static Object[] director(ClassLoader loader) throws Exception {
        var map = checked(loader, "zombie.network.ServerMap", "a02741574b7fb941a9a63bbdd1b3c35a9ad414cabefcb17d9fd3ea16196df654");
        var server = checked(loader, "zombie.network.GameServer", "efc98251a41d4d56a1d5ebd944e0c8a2bfa15270dabfd307107e59191f2ededf");
        var player = checked(loader, "zombie.characters.IsoPlayer", "643585044a88ad1b29e8d5173774f66085c685c363ed10a89c0b79018de2874e");
        var character = checked(loader, "zombie.characters.IsoGameCharacter", "1ccabc492ba130f51486bf38a8400334545852253bbac9c46fff71242ab672f6");
        // Build 42.22.2's ServerMap.characterIn takes chunk coordinates and the width in chunks.
        int width = 5;
        var instance = map.getField("instance");
        var keep = map.getMethod("characterIn", int.class, int.class, int.class);
        var owned = java.util.Collections.newSetFromMap(new java.util.IdentityHashMap<Object, Boolean>());
        var renew = player.getMethod("setTimeSinceLastNetData", int.class);
        Body focus = args -> {
            if (args.length != 2) throw new IllegalArgumentException("focus takes x and y");
            keep.invoke(instance.get(null), Math.floorDiv(tile(args[0]), 8), Math.floorDiv(tile(args[1]), 8), width);
            // updateInternal2 expires remote actors even on the server. A director NPC receives no position packets.
            for (Object actor : owned) renew.invoke(actor, 0);
            return true;
        };

        // The server evicts humans outside Players. This list owns residency, separate from connections and online IDs.
        var cell = Class.forName("zombie.iso.IsoCell", false, loader);
        var desc = Class.forName("zombie.characters.SurvivorDesc", false, loader);
        var create = player.getConstructor(cell, desc, int.class, int.class, int.class);
        var npc = player.getMethod("setNpc", boolean.class);
        var online = player.getMethod("setOnlineID", short.class);
        var remote = player.getField("remote");
        var grid = player.getField("onlineChunkGridWidth");
        var slots = player.getField("players");
        var objects = cell.getMethod("getObjectList");
        @SuppressWarnings("unchecked")
        var residents = (java.util.List<Object>) server.getField("Players").get(null);
        Body survivor = args -> {
            if (args.length != 5) throw new IllegalArgumentException("survivor takes cell, descriptor and x y z");
            Object actor = create.newInstance(args[0], args[1], tile(args[2]), tile(args[3]), tile(args[4]));
            owned.add(actor);
            online.invoke(actor, (short) -1);
            npc.invoke(actor, true);
            remote.setBoolean(actor, true);
            grid.setInt(actor, width);
            residents.add(actor);
            return actor;
        };
        // updateRemotePlayer restores the authoritative position from these fields on every server update.
        var x = character.getField("realx");
        var y = character.getField("realy");
        var z = character.getField("realz");
        Body position = args -> {
            if (args.length != 4 || !owned.contains(args[0])) throw new IllegalArgumentException("expected a director survivor and x y z");
            x.setFloat(args[0], ((Double) args[1]).floatValue());
            y.setFloat(args[0], ((Double) args[2]).floatValue());
            z.setFloat(args[0], ((Double) args[3]).floatValue());
            return true;
        };
        Body resident = args -> {
            if (args.length != 2) throw new IllegalArgumentException("resident takes cell and actor");
            Object actor = args[1];
            if (!owned.contains(actor) || !residents.contains(actor)) return false;
            for (Object local : (Object[]) slots.get(null)) if (local != null) return false;
            return ((java.util.Set<?>) objects.invoke(args[0])).contains(actor);
        };
        var remove = player.getMethod("removeFromWorld");
        var detach = player.getMethod("removeFromSquare");
        Body reset = args -> {
            residents.removeIf(owned::contains);
            for (Object actor : owned) {
                remove.invoke(actor);
                detach.invoke(actor);
            }
            owned.clear();
            return true;
        };
        return new Object[] {"StagehandDirector", new Body[] {focus, survivor, position, resident, reset},
            new String[] {"focus", "survivor", "position", "resident", "reset"}};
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
                a -> Lockstep.observe(),
            };
            String[] clockNames = {"fixed", "frames", "step", "gameSeconds", "wallSeconds", "rate", "setRate", "observeWorkers"};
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
            Object[][] tables = Boolean.getBoolean("stagehand.director")
                ? new Object[][] {director(loader)}
                : new Object[][] {{"StagehandClock", clock, clockNames}, {"StagehandDice", dice, diceNames}};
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
            Agent.say("could not install the lab's Lua functions: " + t);
        }
    }
}
