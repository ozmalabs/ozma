/* Mock ozma-js host used only by the qualification harness self-test.
 *
 * It produces deterministic help/version/dummy output, maps the addon file
 * named by MOCK_ADDON, and emulates the startup confirmation / resize /
 * double-Ctrl-C PTY lifecycle of the real host.  It is never used by the real
 * integration run.
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static volatile sig_atomic_t interrupt_count = 0;

static void write_all(const char *text) {
  size_t len = strlen(text);
  while (len > 0) {
    ssize_t written = write(STDOUT_FILENO, text, len);
    if (written <= 0) {
      break;
    }
    text += written;
    len -= (size_t)written;
  }
}

static void on_resize(int signo) {
  (void)signo;
  write_all("Confirm with number keys (resized)\r\n");
}

static void on_interrupt(int signo) {
  (void)signo;
  interrupt_count += 1;
  if (interrupt_count >= 2) {
    _exit(0);
  }
  write_all("interrupt noted, press Ctrl+C again\r\n");
}

static int map_addon_if_requested(void) {
  const char *path = getenv("MOCK_ADDON");
  if (path == NULL || path[0] == '\0') {
    return 0;
  }
  int fd = open(path, O_RDONLY);
  if (fd < 0) {
    return 0;
  }
  struct stat st;
  if (fstat(fd, &st) != 0 || st.st_size <= 0) {
    close(fd);
    return 0;
  }
  void *mapping = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
  close(fd);
  return mapping == MAP_FAILED ? 0 : 0;
}

int main(int argc, char **argv) {
  (void)map_addon_if_requested();
  if (argc >= 3 && strcmp(argv[2], "--version") == 0) {
    write_all("mock-ozma-host 0.0.0\r\n");
    return 0;
  }
  if (argc >= 3 && strcmp(argv[2], "--help") == 0) {
    write_all(
        "Usage: mock-ozma-host [options] ENTRY\n"
        "\n"
        "Options:\n"
        "  --help       Show this help\n"
        "  --version    Show version\n");
    return 0;
  }
  if (isatty(STDIN_FILENO) || isatty(STDOUT_FILENO)) {
    struct sigaction winch_action;
    struct sigaction int_action;
    memset(&winch_action, 0, sizeof(winch_action));
    memset(&int_action, 0, sizeof(int_action));
    winch_action.sa_handler = on_resize;
    int_action.sa_handler = on_interrupt;
    sigemptyset(&winch_action.sa_mask);
    sigemptyset(&int_action.sa_mask);
    sigaction(SIGWINCH, &winch_action, NULL);
    sigaction(SIGINT, &int_action, NULL);
    write_all("Confirm with number keys\r\n");
    for (;;) {
      pause();
    }
  }
  write_all("mock-dummy-entry-output\n");
  return 0;
}
