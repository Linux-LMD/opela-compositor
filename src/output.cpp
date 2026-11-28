#include "server.hpp"

namespace opela::compositor {

Output::Output(Server& server, wlr_output* output) : server_{server}, output_{output} {
  frame_.connect(output->events.frame, [this](void*) {
    wlr_scene_output* scene_output = wlr_scene_get_scene_output(server_.scene(), output_);
    if (scene_output == nullptr) {
      return;
    }
    wlr_scene_output_commit(scene_output, nullptr);
    timespec now{};
    clock_gettime(CLOCK_MONOTONIC, &now);
    wlr_scene_output_send_frame_done(scene_output, &now);
  });

  request_state_.connect(output->events.request_state, [this](wlr_output_event_request_state* ev) {
    if (wlr_output_commit_state(output_, ev->state)) server_.on_output_changed(output_);
  });

  destroy_.connect(output->events.destroy, [this](void*) {
    frame_.disconnect();
    request_state_.disconnect();
    destroy_.disconnect();
    server_.unregister_output(this);
    server_.retire(*this);
  });
}

}  // namespace opela::compositor
