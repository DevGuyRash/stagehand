package stagehand.agent;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.ByteBuffer;

/**
 * Starts the stock game with no display: GLFW's own null platform with a software OpenGL context (OSMesa), so no
 * window system is needed, and the loading screen's "click to start" answered on the game thread where the game reads
 * it (the agent's display=none), so no input tool is needed. The game's own classes are found by name at run time.
 */
public final class Headless {
    private static final int GLFW_PLATFORM = 0x00050003;
    private static volatile boolean started;
    private static final int GLFW_PLATFORM_NULL = 0x00060005;

    private Headless() {}

    public static void main(String[] args) throws Throwable {
        ClassLoader loader = ClassLoader.getSystemClassLoader();
        Class<?> configuration = Class.forName("org.lwjgl.system.Configuration", true, loader);
        Object explicit = configuration.getField("OPENGL_EXPLICIT_INIT").get(null);
        explicit.getClass().getMethod("set", Object.class).invoke(explicit, Boolean.TRUE);
        Class<?> glfw = Class.forName("org.lwjgl.glfw.GLFW", true, loader);
        if (!(boolean) glfw.getMethod("glfwPlatformSupported", int.class).invoke(null, GLFW_PLATFORM_NULL)) {
            throw new IllegalStateException("the game's GLFW has no null platform");
        }
        glfw.getMethod("glfwInitHint", int.class, int.class).invoke(null, GLFW_PLATFORM, GLFW_PLATFORM_NULL);
        if (!(boolean) glfw.getMethod("glfwInit").invoke(null)) throw new IllegalStateException("GLFW's null platform did not start");
        Method procAddress = glfw.getMethod("glfwGetProcAddress", ByteBuffer.class);
        Class<?> provider = Class.forName("org.lwjgl.system.FunctionProvider", true, loader);
        InvocationHandler lookup = (proxy, method, a) -> {
            if (method.getName().equals("getFunctionAddress") && a != null && a.length == 1 && a[0] instanceof ByteBuffer name) {
                return procAddress.invoke(null, name);
            }
            if (method.isDefault()) return InvocationHandler.invokeDefault(proxy, method, a);
            return switch (method.getName()) {
                case "toString" -> "GLFW's function provider";
                case "hashCode" -> System.identityHashCode(proxy);
                case "equals" -> proxy == a[0];
                default -> throw new UnsupportedOperationException(method.getName());
            };
        };
        Object functions = Proxy.newProxyInstance(loader, new Class<?>[] {provider}, lookup);
        Class.forName("org.lwjgl.opengl.GL", true, loader).getMethod("create", provider).invoke(null, functions);
        System.out.println("STAGEHAND headless glfw=" + glfw.getMethod("glfwGetVersionString").invoke(null)
            + " platform=" + glfw.getMethod("glfwGetPlatform").invoke(null));
        started = true;
        Method main = Class.forName("zombie.gameStates.MainScreenState", true, loader).getMethod("main", String[].class);
        try {
            main.invoke(null, (Object) args);
        } catch (java.lang.reflect.InvocationTargetException e) {
            throw e.getCause();
        }
    }

    /**
     * The loading screen's one read of the mouse (fitted by the agent with display=none): pressed whenever this
     * launcher started the game, so the screen's own checks (the world loaded, the prompt shown) decide when it goes on.
     */
    public static boolean click(boolean pressed) {
        return pressed || started;
    }
}
