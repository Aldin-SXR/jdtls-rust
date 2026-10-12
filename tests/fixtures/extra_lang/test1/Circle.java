package test1;

import java.util.List;

public class Circle implements Shape, Comparable<Circle> {
    public static final int SIDES = 0;
    private double radius;
    private boolean visible;

    public Circle(double radius) {
        this.radius = radius;
    }

    public double getRadius() {
        return radius;
    }

    public void setRadius(double radius) {
        this.radius = radius;
    }

    public boolean isVisible() {
        return visible;
    }

    public void setVisible(boolean visible) {
        this.visible = visible;
    }

    @Override
    public double area() {
        return Math.PI * radius * radius;
    }

    @Override
    public int compareTo(Circle other) {
        return Double.compare(radius, other.radius);
    }

    public static Circle unit() {
        return new Circle(1);
    }

    public <T extends Number> T convert(T value, List<? super T> sink) {
        sink.add(value);
        return value;
    }
}
