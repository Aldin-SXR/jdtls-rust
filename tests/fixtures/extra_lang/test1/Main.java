package test1;

import static test1.util.Helper.shout;

import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;
import test1.util.Helper;

// region constants
/**
 * Entry point.
 */
public class Main {
    enum Color {
        RED, GREEN;

        Color next() {
            return values()[(ordinal() + 1) % 2];
        }
    }

    record Point(int x, int y) {
        int sum() {
            return x + y;
        }
    }

    sealed interface Node permits Leaf, Branch {
    }

    record Leaf(int value) implements Node {
    }

    record Branch(Node left, Node right) implements Node {
    }

    static <T extends Comparable<T>> T max(T a, T b) {
        return a.compareTo(b) > 0 ? a : b;
    }

    static int depth(Node node) {
        return switch (node) {
            case Leaf l -> 1;
            case Branch b -> 1 + Math.max(depth(b.left()), depth(b.right()));
        };
    }

    public static void main(String[] args) {
        Shape s = new Circle(2);
        double a = s.area();
        Circle c = Circle.unit();
        c.setRadius(3.0);
        System.out.println(c.getRadius() + a + Circle.SIDES);
        int local = 3;
        local++;
        outer:
        for (int i = 0; i < local; i++) {
            for (int j = 0; j < i; j++) {
                if (j == 2) {
                    continue outer;
                }
                System.out.println(i + j);
            }
        }
        Point p = new Point(1, 2);
        System.out.println(p.x() + p.sum());
        Color col = Color.RED;
        col = col.next();
        String str = max("a", "b");
        Runnable r = () -> System.out.println(local2());
        Function<String, Integer> f = text -> text.length();
        List<String> names = new ArrayList<>();
        names.add(shout("x"));
        names.add(Helper.GREETING);
        var v = Helper.first(names);
        Object anon = new Object() {
            @Override
            public String toString() {
                return "anon" + v;
            }
        };
        String block = """
            Hello
              World""";
        new Caller().twice(new Derived2());
    }

    static int local2() {
        return 0;
    }
}
// endregion
