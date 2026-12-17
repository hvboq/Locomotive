import assert from 'node:assert/strict';
import test from 'node:test';
import { formatLastPlayed, formatPlaytime } from '../src/format.ts';
import type { BacklogGame } from '../src/types.ts';
import {
  buildGamesCsv,
  buildGamesMarkdown,
  filterAndSortGames,
  pickTreasureGame,
  type GameFilterOptions,
} from '../src/utils/games.ts';

function makeGame(overrides: Partial<BacklogGame>): BacklogGame {
  return {
    app_id: 100,
    name: 'Test Game',
    playtime_forever: 0,
    last_played_at: null,
    is_dormant_over_year: false,
    bucket: 'unplayed',
    header_image_url: 'https://example.com/header.jpg',
    store_url: 'https://store.steampowered.com/app/100',
    launch_url: 'steam://run/100',
    metacritic_score: 85,
    metacritic_url: null,
    genres: ['액션'],
    release_date: '2024년 1월 1일',
    short_description: '테스트 게임 설명',
    is_free: false,
    price_formatted: '₩ 11,000',
    price_initial_formatted: null,
    price_final_cents: 1_100_000,
    discount_percent: 0,
    metacritic_status: 'loaded',
    cached: true,
    ...overrides,
  };
}

const DEFAULT_FILTERS: GameFilterOptions = {
  bucketFilter: 'all',
  searchQuery: '',
  onlyWithScore: false,
  onlyMustPlay: false,
  priceFilter: 'all',
  selectedGenre: '',
  onlyBookmarked: false,
  showHidden: false,
  sortBy: 'metacritic_desc',
};

test('formatPlaytime formats zero, minutes, and hours cleanly', () => {
  assert.equal(formatPlaytime(0, true), '미플레이');
  assert.equal(formatPlaytime(45), '45분');
  assert.equal(formatPlaytime(45, true), '45분 플레이');
  assert.equal(formatPlaytime(140, true), '2시간 20분 플레이');
  assert.equal(formatPlaytime(6000), '100시간');
});

test('formatLastPlayed handles relative days, months, years, and missing timestamps', () => {
  const now = 1_750_000_000;
  assert.equal(formatLastPlayed(null, 0, now), null);
  assert.equal(formatLastPlayed(null, 300, now), '오래전 플레이 (기록 없음)');
  assert.equal(formatLastPlayed(now - 3600, 30, now), '오늘 플레이');
  assert.equal(formatLastPlayed(now - 10 * 86_400, 30, now), '10일 전');
  assert.equal(formatLastPlayed(now - 400 * 86_400, 30, now)?.startsWith('1년 1개월 전'), true);
});

test('filterAndSortGames respects bucket, price, bookmarks, hidden, and search', () => {
  const games = [
    makeGame({
      app_id: 1,
      name: 'Portal 2',
      playtime_forever: 0,
      metacritic_score: 95,
      discount_percent: 80,
      price_final_cents: 220_000,
      price_formatted: '₩ 2,200',
      short_description: 'Co-op puzzle masterpiece',
    }),
    makeGame({
      app_id: 2,
      name: 'Banana',
      playtime_forever: 15,
      bucket: 'under_one_hour',
      is_dormant_over_year: true,
      metacritic_score: null,
      is_free: true,
      price_formatted: '무료',
      price_final_cents: 0,
      genres: ['캐주얼', '인디'],
    }),
    makeGame({
      app_id: 3,
      name: 'The Witcher 3',
      playtime_forever: 620,
      bucket: 'dormant_over_year',
      is_dormant_over_year: true,
      last_played_at: 1_650_000_000,
      metacritic_score: 93,
      price_final_cents: 3480_000,
      price_formatted: '₩ 34,800',
      genres: ['RPG'],
    }),
  ];

  // Hidden excludes app_id 1 unless showHidden is true
  const withoutHidden = filterAndSortGames(games, DEFAULT_FILTERS, new Set(), new Set([1]));
  assert.deepEqual(
    withoutHidden.map((g) => g.app_id),
    [3, 2],
  );

  const withHidden = filterAndSortGames(
    games,
    { ...DEFAULT_FILTERS, showHidden: true },
    new Set(),
    new Set([1]),
  );
  assert.deepEqual(
    withHidden.map((g) => g.app_id),
    [1, 3, 2],
  );

  // Discount filter + description search
  const discounted = filterAndSortGames(
    games,
    { ...DEFAULT_FILTERS, priceFilter: 'discounted', searchQuery: 'puzzle' },
    new Set(),
    new Set(),
  );
  assert.deepEqual(
    discounted.map((g) => g.app_id),
    [1],
  );

  // Bookmarked + dormant_over_year
  const bookmarkedDormant = filterAndSortGames(
    games,
    { ...DEFAULT_FILTERS, bucketFilter: 'dormant_over_year', onlyBookmarked: true },
    new Set([2]),
    new Set(),
  );
  assert.deepEqual(
    bookmarkedDormant.map((g) => g.app_id),
    [2],
  );

  // Sort by last_played_asc puts played games before unplayed
  const lastPlayedOrder = filterAndSortGames(
    games,
    { ...DEFAULT_FILTERS, sortBy: 'last_played_asc' },
    new Set(),
    new Set(),
  );
  assert.deepEqual(
    lastPlayedOrder.map((g) => g.app_id),
    [2, 3, 1],
  );
});

test('pickTreasureGame avoids repeating excluded item and weights high scores', () => {
  const low = makeGame({ app_id: 1, metacritic_score: null });
  const high = makeGame({ app_id: 2, metacritic_score: 92 });
  assert.equal(pickTreasureGame([], true), null);
  assert.equal(pickTreasureGame([low, high], true, 1, () => 0.99)?.app_id, 2);
  // Total weight with [low(1), high(5)] = 6; rng=0.5 -> target=3 -> picks high
  assert.equal(pickTreasureGame([low, high], true, null, () => 0.5)?.app_id, 2);
});

test('buildGamesCsv and buildGamesMarkdown escape fields and include details', () => {
  const game = makeGame({
    app_id: 620,
    name: 'Portal "2", Edition',
    metacritic_score: 95,
    genres: ['액션', '어드벤처'],
  });
  const csv = buildGamesCsv([game], 1_750_000_000);
  assert.equal(csv.startsWith('\uFEFF'), true);
  assert.equal(csv.includes('"Portal ""2"", Edition"'), true);
  assert.equal(csv.includes('액션 / 어드벤처'), true);

  const md = buildGamesMarkdown([game], 'Tester');
  assert.equal(md.includes('Tester — 내 라이브러리에서 보물찾기 (1개)'), true);
  assert.equal(md.includes('메타크리틱 95'), true);
});
