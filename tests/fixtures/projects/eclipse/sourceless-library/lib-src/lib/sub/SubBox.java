package lib.sub;
import lib.*;
public class SubBox<T> extends Box<T> { @Override public T get() { return super.get(); } public Box<T> wrap(T t) { return new Box<T>(t); } public void area(int a, String... n) { } }
