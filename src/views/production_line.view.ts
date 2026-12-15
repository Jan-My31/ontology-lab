import * as UI from '@objectstack/spec/ui';

/**
 * Production Line Views
 */
const productionLineViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_production_line',
  list: {
    label: 'All Production Lines',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'code' },
      { field: 'status' },
      { field: 'daily_capacity' },
      { field: 'site' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default productionLineViews;
