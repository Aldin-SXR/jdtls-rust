package lib;
import java.util.*;
public class Box<T> implements Shape<T> {
  public T value; protected Node<T> head; static int count; Box<String> named; Box raw; List<Box<T>> many; Box<T>[] array;
  public Box() { count++; }
  public Box(T value) { this(); this.value = value; }
  public T get() { return value; }
  public void put(T v) { value = v; helper(v); }
  public void area(int a, String... names) { count += a; area(a + 1, names); }
  private void helper(T v) { put(v); }
  public Box<T> self() { return this; }
  public Box<Integer> ints() { return new Box<Integer>(1); }
  public Box<? extends Number> wild() { return null; }
  public <U extends Box<T>> U conv(U u) { return u; }
  public static class Node<E> { E item; Node<E> next; public Node(E e) { item = e; } public Node<E> link(Node<E> n) { next = n; return this; } }
  public void visit(Node<T> n) { visit(n.next); }
  public String toString() { return "Box" + value; }
}
