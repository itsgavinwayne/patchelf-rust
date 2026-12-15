/* Linked with sample_notes.ld and sample_notes.s: note sections in the data
 * segment, under one PT_NOTE, that do not move when the headers are relaid
 * out; the note in the header segment does. */
#include <stdio.h>
int main(void) { printf("notes\n"); return 0; }
