from build123d import *

wall_t = 2.4
floor_t = 3.0
board_x = 85.0
board_y = 56.0

with BuildPart() as base:
    Box(board_x + 2 * wall_t + 7.0, board_y + 2 * wall_t + 6.0, 12.0)
    offset(amount=-wall_t, openings=base.faces().sort_by(Axis.Z)[-1])

show_object(base.part, name="base")
