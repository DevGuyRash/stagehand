package stagehand.agent;

// Boundary stand-in for the agent's Clock, compiled only with this no-game Dice test.
final class Clock {
    static volatile Thread game;

    static Thread gameThread() {
        return game;
    }
}
