/* Functions that the library has by another name. */
int k_first(int a);
int k_pragma(int a);
#pragma redefine_extname k_pragma another_name
#pragma redefine_extname k_not_there another_name
