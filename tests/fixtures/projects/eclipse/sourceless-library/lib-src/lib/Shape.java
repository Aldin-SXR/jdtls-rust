package lib;
public interface Shape<T> { T get(); void put(T v); void area(int a, String... names); default void visit(Box.Node<T> n) { } }
