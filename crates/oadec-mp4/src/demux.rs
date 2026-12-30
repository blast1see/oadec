//! The head of a file: its boxes up to the one that lists the tracks.

use std::io::{Read, Seek};

use crate::boxes::{SIGNATURE, is_mp4};
use crate::error::{Error, Fault};
use crate::input::Input;
use crate::movie::{Movie, movie};
use crate::reader::{Start, TrackReader};
use crate::tracks::{Track, TrackKey};

/// An MP4 file whose tracks are known and none of which is read yet.
#[derive(Debug)]
pub struct Demux<R> {
    input: Input<R>,
    movie: Movie,
    /// Where `moov` is.
    movie_at: u64,
    /// The first media data before it.
    media: Option<u64>,
}

impl<R: Read + Seek> Demux<R> {
    /// Opens an input that can seek, from where it stands. What is not read
    /// is seeked over, `moov` may be anywhere in the file, and its sample
    /// tables are read a page at a time while a track is.
    ///
    /// # Errors
    ///
    /// When the input is not an MP4 file, ends or breaks before its tracks
    /// are known, or fails.
    pub fn probe_seekable(input: R) -> Result<Self, Error> {
        Self::open(Input::seeking(input)?)
    }
}

impl<R: Read> Demux<R> {
    /// Opens an input that is read forward and never seeked: a pipe. The
    /// sample tables of the tracks that can be read are held in memory.
    ///
    /// # Errors
    ///
    /// As [`Self::probe_seekable`], and when the tracks come after the media
    /// data.
    pub fn probe(input: R) -> Result<Self, Error> {
        Self::open(Input::forward(input))
    }

    /// Every track of the file, those that cannot be read among them.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.movie.tracks
    }

    /// Whether the file says that its samples are, or go on, in fragments.
    /// How many there are is not known before its end: one that was cut
    /// between two of them reads like one that is whole.
    #[must_use]
    pub fn fragmented(&self) -> bool {
        self.movie.fragmented
    }

    /// The bytes of the track `key` names, as one stream.
    ///
    /// # Errors
    ///
    /// When there is no such track, it is one that cannot be read, or its
    /// sample tables contradict each other or are too large for a pipe.
    pub fn select(mut self, key: TrackKey) -> Result<TrackReader<R>, Error> {
        let tracks = &mut self.movie.tracks;
        let index = tracks.iter().position(|track| track.key() == key);
        let index = index.ok_or(Error::NoSuchTrack(key))?;
        let track = tracks.swap_remove(index);
        let tables = self.movie.tables.swap_remove(index);
        if let Some(why) = track.unsupported {
            return Err(Error::Unsupported { track: key.id, why });
        }
        let tables = tables.expect("a track that can be read has its tables");
        // those of the others go before anything is read
        self.movie.tables = Vec::new();
        if tables.passed() {
            return Err(Error::TablesTooLarge { track: key.id });
        }
        tables.check(&mut self.input, track.entries)?;
        if let Some(media) = self.media {
            self.input.jump(media);
        }
        TrackReader::new(
            self.input,
            Start {
                track,
                tables,
                fragmented: self.movie.fragmented,
                defaults: self.movie.defaults,
                movie_at: self.movie_at,
            },
        )
    }

    fn open(mut input: Input<R>) -> Result<Self, Error> {
        if !is_mp4(input.peek(SIGNATURE)?) {
            return Err(Error::NotMp4);
        }
        let mut media = None;
        loop {
            let at = input.offset();
            let none = Error::damaged(at, Fault::NoMovie);
            let header = input.header(None)?.ok_or(none.clone())?;
            match &header.kind {
                b"moov" => {
                    let movie = movie(&mut input, &header)?;
                    return Ok(Self {
                        input,
                        movie,
                        movie_at: at,
                        media,
                    });
                }
                b"!mov" | b"!mof" => return Err(Error::damaged(at, Fault::CompressedMovie)),
                b"moof" => return Err(none),
                b"mdat" if !input.seekable() => return Err(Error::MovieAfterMedia),
                b"mdat" => _ = media.get_or_insert(at),
                _ => {}
            }
            // media data without an end are the last of the file
            input.skip_to(header.end.ok_or(none)?)?;
        }
    }
}
