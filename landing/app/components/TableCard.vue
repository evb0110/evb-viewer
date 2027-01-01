<template>
  <LandingCard class="table-card">
    <div class="table-wrap">
      <table class="platform-table">
        <thead>
          <tr>
            <th
              v-for="column in columns"
              :key="column"
              scope="col"
            >
              {{ column }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="row in rows"
            :key="row.id"
          >
            <td
              v-for="(cell, index) in row.cells"
              :key="columns[index]"
              >{{ cell }}</td
            >
          </tr>
        </tbody>
      </table>
    </div>
  </LandingCard>
</template>

<script setup lang="ts">
defineProps<{
  columns: readonly string[];
  rows: ReadonlyArray<{ id: string; cells: readonly string[] }>;
}>();
</script>
