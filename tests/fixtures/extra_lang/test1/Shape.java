package test1;

/**
 * A shape.
 */
public interface Shape {
    double area();

    default String describe() {
        return "Shape " + area();
    }
}
