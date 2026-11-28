#include <sys/wait.h>
#include <unistd.h>

#include <csignal>
#include <cstdio>
#include <cstring>
#include <print>
#include <string>
#include <vector>

#include "server.hpp"

namespace {

// Double fork : le processus lancé est rattaché à init, donc pas de zombie, et on évite de
// toucher à SIGCHLD (l'ignorer casserait le waitpid de wlroots et les fils de Xwayland).
void spawn(const std::string& command) {
  const pid_t pid = fork();
  if (pid < 0) {
    std::println(stderr, "fork a échoué pour : {}", command);
    return;
  }
  if (pid == 0) {
    if (fork() == 0) {
      setsid();
      // Le compositeur bloque SIGINT/SIGTERM (reçus par sa boucle) : ses programmes, non.
      sigset_t none;
      sigemptyset(&none);
      sigprocmask(SIG_SETMASK, &none, nullptr);
      execl("/bin/sh", "sh", "-c", command.c_str(), static_cast<char*>(nullptr));
      _exit(127);
    }
    _exit(0);
  }
  waitpid(pid, nullptr, 0);
}

void print_usage() {
  std::println("Usage : opela-compositor [-s <commande>]... [-h]\n"
               "  -s, --startup <cmd>  lance <cmd> au démarrage (répétable)\n"
               "  -h, --help           affiche cette aide");
}

}  // namespace

int main(int argc, char** argv) {
  std::vector<std::string> startup;
  for (int i = 1; i < argc; ++i) {
    const std::string_view arg{argv[i]};
    if ((arg == "-s" || arg == "--startup") && i + 1 < argc) {
      startup.emplace_back(argv[++i]);
    } else if (arg == "-h" || arg == "--help") {
      print_usage();
      return 0;
    } else {
      print_usage();
      return 2;
    }
  }

  wlr_log_init(WLR_INFO, nullptr);

  auto server = opela::compositor::Server::create();
  if (!server) {
    std::println(stderr, "opela-compositor : {}", server.error());
    return 1;
  }
  if (auto started = (*server)->start(); !started) {
    std::println(stderr, "opela-compositor : {}", started.error());
    return 1;
  }
  for (const auto& command : startup) spawn(command);

  (*server)->run();
  return 0;
}
