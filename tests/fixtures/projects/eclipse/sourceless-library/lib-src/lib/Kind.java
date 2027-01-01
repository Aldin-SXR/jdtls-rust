package lib; public enum Kind { ONE, TWO; public Kind next() { return this == ONE ? TWO : ONE; } }
