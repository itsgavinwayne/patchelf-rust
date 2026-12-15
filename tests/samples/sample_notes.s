.section .note.late0, "a", %note
    .align 4
    .long 1f - 0f
    .long 3f - 2f
    .long 1
0:  .asciz "late-zero"
1:  .align 4
2:  .long 7
3:  .align 4

.section .note.late1, "a", %note
    .align 4
    .long 1f - 0f
    .long 3f - 2f
    .long 1
0:  .asciz "late-one"
1:  .align 4
2:  .long 8
3:  .align 4

.section .note.early, "a", %note
    .align 4
    .long 1f - 0f
    .long 3f - 2f
    .long 1
0:  .asciz "early"
1:  .align 4
2:  .long 9
3:  .align 4
