
f = method(Binary => true)
f(ZZ, ZZ, ZZ) := identity
V' := new A of E from (name => ())
ferr := x -> erro n

EnumType = new Type of Type
EnumItem = new EnumType of String
E = new EnumType of Net
E = new String from "a"
E = new WrapperType from 2
E = new Type from 2

S = ZZ/101[a..d, DegreeRank=>4];
I = intersect(ideal(a,b),ideal(c,d))
F = dual freeResolution I
C = freeResolution (S^1/I)
Cdual = dual C
prune HH_(-2) Cdual
