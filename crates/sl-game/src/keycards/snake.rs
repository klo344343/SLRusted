//! Chaos keycard Snake spectator state. The original owner client plays the
//! minigame; the server mirrors its normal display messages and snapshots.
use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use std::collections::VecDeque;

use super::{autosync, chaos};

const DELTA: u8 = 1;
const FOOD: u8 = 2;
const GAME_OVER: u8 = 4;
const RESET: u8 = 8;
const STEP_FOOD: u8 = DELTA | FOOD;
const END_GAME: u8 = DELTA | GAME_OVER;
const RESET_GAME: u8 = DELTA | FOOD | RESET;
const NO_POSITION: u8 = 127;
// Authored on the 15.0 Dedicated KeycardChaos prefab.
const WIDTH: i8 = 18;
const HEIGHT: i8 = 11;
const START: i8 = 5;
const MAX_LENGTH: usize = 100;

type Cell = [i8; 2];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Move(Cell),
    Step(Cell, Option<Option<Cell>>),
    GameOver,
    Reset(Option<Cell>),
    Ignore,
}

impl Command {
    pub(crate) fn read(body: &[u8]) -> Result<Self, ReadError> {
        let mut r = NetworkReader::new(body);
        let invalid = ReadError::InvalidData("invalid chaos card snake message");
        let command = match r.read_u8()? {
            chaos::SNAKE_MOVEMENT => Self::Move(direction(&mut r)?),
            chaos::SNAKE_SYNC => {
                let flags = r.read_u8()?;
                if flags & DELTA == 0 {
                    // Only the server sends full snapshots.
                    return Ok(Self::Ignore);
                }
                let movement = point(&mut r)?.unwrap_or([0, 0]);
                let food = if flags & FOOD != 0 {
                    let cell = point(&mut r)?;
                    if cell
                        .is_some_and(|[x, y]| !(0..WIDTH).contains(&x) || !(0..HEIGHT).contains(&y))
                    {
                        return Err(invalid);
                    }
                    Some(cell)
                } else {
                    None
                };
                match (flags, movement, food) {
                    (DELTA, movement, None) if cardinal(movement) => Self::Step(movement, None),
                    (STEP_FOOD, movement, Some(food)) if cardinal(movement) => {
                        Self::Step(movement, Some(food))
                    }
                    (END_GAME, [0, 0], None) => Self::GameOver,
                    (RESET_GAME, [0, 0], Some(food)) => Self::Reset(food),
                    _ => return Err(invalid),
                }
            }
            _ => return Ok(Self::Ignore),
        };
        if r.remaining() != 0 {
            return Err(invalid);
        }
        Ok(command)
    }
}

fn cardinal([x, y]: Cell) -> bool {
    matches!((x, y), (0, -1 | 1) | (-1 | 1, 0))
}

fn direction(r: &mut NetworkReader<'_>) -> Result<Cell, ReadError> {
    let dir = [r.read_i8()?, r.read_i8()?];
    if cardinal(dir) {
        Ok(dir)
    } else {
        Err(ReadError::InvalidData("invalid chaos card movement"))
    }
}

fn point(r: &mut NetworkReader<'_>) -> Result<Option<Cell>, ReadError> {
    let x = r.read_u8()?;
    if x == NO_POSITION {
        return Ok(None);
    }
    Ok(Some([x as i8, r.read_i8()?]))
}

/// Only observed remote state is needed, not input queues or scoring logic.
pub(crate) struct DisplayState {
    body: VecDeque<Cell>,
    food: Option<Cell>,
    game_over: bool,
}

impl Default for DisplayState {
    fn default() -> Self {
        Self {
            body: (1..=START)
                .map(|offset| [WIDTH / 2 - offset, HEIGHT / 2])
                .collect(),
            food: None,
            game_over: false,
        }
    }
}

impl DisplayState {
    pub(crate) fn apply(&mut self, command: Command) {
        match command {
            Command::Step([dx, dy], new_food) => {
                let [x, y] = self.body[0];
                self.body
                    .push_front([(x + dx).rem_euclid(WIDTH), (y + dy).rem_euclid(HEIGHT)]);
                self.game_over = false;
                if let Some(food) = new_food {
                    self.food = food;
                    if self.body.len() < MAX_LENGTH {
                        return;
                    }
                }
                self.body.pop_back();
            }
            Command::GameOver => self.game_over = true,
            Command::Reset(food) => {
                *self = Self::default();
                self.food = food;
            }
            Command::Move(_) | Command::Ignore => {}
        }
    }

    fn write_snapshot(&self, w: &mut NetworkWriter) {
        w.write_u8(FOOD | if self.game_over { GAME_OVER } else { 0 })
            .write_i8(0)
            .write_i8(0);
        if let Some([x, y]) = self.food {
            w.write_i8(x).write_i8(y);
        } else {
            w.write_u8(NO_POSITION);
        }
        w.write_u8(self.body.len() as u8);
        for &[x, y] in &self.body {
            w.write_i8(x).write_i8(y);
        }
    }
}

pub(crate) fn snapshot<'a>(
    entries: impl Iterator<Item = (&'a u16, &'a DisplayState)>,
) -> Option<Vec<u8>> {
    let mut w = NetworkWriter::new();
    w.write_u8(autosync::CUSTOM)
        .write_u8(chaos::SNAKE_FULL_SYNC);
    for (serial, state) in entries {
        w.write_u16(*serial);
        state.write_snapshot(&mut w);
        // AutosyncMessage's maximum representable body (byte 255 + u16 remainder).
        if w.as_bytes().len() > 255 + usize::from(u16::MAX) {
            return None;
        }
    }
    Some(w.into_bytes())
}
