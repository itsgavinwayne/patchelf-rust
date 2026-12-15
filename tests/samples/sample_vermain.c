/* Links against sample_verlib.c (fixture so-ver-le) through its versioned
 * symbol, so its .gnu.version_r names libver.so.1. */
int ver_value(void);
int main(void) { return ver_value() == 7 ? 0 : 1; }
